//! The unified inbox: every room of every enabled account, merged, filtered and sorted.
//!
//! Each account pushes [`RoomSummary`] updates in; the UI reads [`UnifiedInbox::snapshot`] and
//! subscribes to [`UnifiedInbox::subscribe`] (a version counter) to know when to re-read. This
//! keeps the GPUI side trivial: on tick, re-query with the current filter and diff in the view.

use std::collections::{BTreeMap, HashMap, HashSet};

use eyeball::{SharedObservable, Subscriber};
use matrix_sdk::ruma::OwnedRoomId;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use accord_store::AccountId;

use crate::rooms::{Membership, RoomKey, RoomSummary};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InboxFilter {
    /// Only these accounts (None = all).
    pub accounts: Option<Vec<AccountId>>,
    pub unread_only: bool,
    pub mentions_only: bool,
    pub dms_only: bool,
    pub groups_only: bool,
    pub favourites_only: bool,
    pub invites_only: bool,
    /// Bridge protocol id (`whatsapp`), or `"matrix"` for non-bridged rooms.
    pub network: Option<String>,
    /// Only direct children of this space (as seen by the space's account).
    pub space: Option<RoomKey>,
    /// "Home": Matrix DMs and rooms that are neither bridged nor inside any space.
    pub home: bool,
    /// Case-insensitive substring over name / alias / preview.
    pub query: Option<String>,
    pub include_spaces: bool,
    pub include_bridge_management: bool,
    pub include_left: bool,
    /// Only Beeper's own rooms (Note to self, Reminders, …). They are excluded otherwise.
    pub beeper_system: bool,
    /// Show only archived chats (otherwise archived chats are left out).
    pub archived: bool,
    /// Also list chats that are folded into a Beeper merged chat.
    pub include_merged_members: bool,
}

impl InboxFilter {
    fn matches(&self, r: &RoomSummary) -> bool {
        if let Some(acc) = &self.accounts {
            if !acc.contains(&r.key.account) {
                return false;
            }
        }
        if r.is_space && !self.include_spaces {
            return false;
        }
        if r.is_archived != self.archived {
            return false;
        }
        if r.is_bridge_management && !self.include_bridge_management {
            return false;
        }
        if matches!(r.membership, Membership::Left | Membership::Banned) && !self.include_left {
            return false;
        }
        if self.unread_only && !r.has_unread() && r.membership != Membership::Invited {
            return false;
        }
        if self.mentions_only && r.unread_mentions == 0 {
            return false;
        }
        if self.dms_only && !r.is_dm {
            return false;
        }
        if self.groups_only && r.is_dm {
            return false;
        }
        if self.favourites_only && !r.is_favourite {
            return false;
        }
        if self.invites_only && r.membership != Membership::Invited {
            return false;
        }
        if let Some(net) = &self.network {
            let merged_match = r.merged_networks.iter().any(|b| &b.protocol == net);
            match (&r.bridge, net.as_str()) {
                _ if merged_match => {}
                (None, "matrix") if r.merged_networks.is_empty() => {}
                (Some(b), n) if b.protocol == n => {}
                _ => return false,
            }
        }
        if self.home
            && (r.bridge.is_some()
                || !r.parent_spaces.is_empty()
                || r.is_beeper_system
                || !r.merged_networks.is_empty())
        {
            return false;
        }
        // Beeper's own rooms are not chats; Beeper's clients never list them.
        if self.beeper_system != r.is_beeper_system {
            return false;
        }
        if let Some(space) = &self.space {
            if r.key.account != space.account || !r.parent_spaces.contains(&space.room) {
                return false;
            }
        }
        if let Some(q) = self.query.as_deref().filter(|q| !q.is_empty()) {
            let q = q.to_lowercase();
            let hay = [Some(&r.name), r.canonical_alias.as_ref(), r.preview.as_ref().map(|p| &p.body)];
            if !hay.into_iter().flatten().any(|s| s.to_lowercase().contains(&q)) {
                return false;
            }
        }
        true
    }
}

/// Badge numbers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadTotals {
    /// Rooms with anything unread.
    pub rooms: u64,
    pub notifications: u64,
    pub mentions: u64,
    pub invites: u64,
    pub per_account: BTreeMap<AccountId, AccountUnread>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUnread {
    pub rooms: u64,
    pub notifications: u64,
    pub mentions: u64,
    pub invites: u64,
}

/// One entry in the "networks" filter bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSummary {
    /// Protocol id, or `"matrix"`.
    pub protocol: String,
    pub name: String,
    pub rooms: u64,
    pub unread_rooms: u64,
    /// The network's icon (`mxc://`), from its bridge.
    pub avatar: Option<String>,
}

/// Emitted when a room goes from "has notifications" to "read" (here or on another device).
#[derive(Debug, Clone)]
pub struct RoomRead(pub RoomKey);

pub struct UnifiedInbox {
    rooms: std::sync::RwLock<HashMap<RoomKey, RoomSummary>>,
    version: SharedObservable<u64>,
    read_tx: broadcast::Sender<RoomRead>,
}

impl Default for UnifiedInbox {
    fn default() -> Self {
        Self { rooms: Default::default(), version: SharedObservable::new(0), read_tx: broadcast::channel(256).0 }
    }
}

impl UnifiedInbox {
    fn bump(&self) {
        self.version.update(|v| *v += 1);
    }

    /// Ticks every time anything in the inbox changes.
    pub fn subscribe(&self) -> Subscriber<u64> {
        self.version.subscribe()
    }

    pub fn subscribe_read(&self) -> broadcast::Receiver<RoomRead> {
        self.read_tx.subscribe()
    }

    pub(crate) fn upsert(&self, summary: RoomSummary) {
        let mut rooms = self.rooms.write().unwrap();
        let prev = rooms.insert(summary.key.clone(), summary.clone());
        drop(rooms);
        match prev {
            Some(p) if p == summary => return,
            Some(p) if p.unread_notifications > 0 && summary.unread_notifications == 0 && !summary.is_marked_unread => {
                let _ = self.read_tx.send(RoomRead(summary.key.clone()));
            }
            _ => {}
        }
        self.bump();
    }

    /// Insert a summary directly (UI demos and screenshots without a homeserver).
    #[doc(hidden)]
    pub fn insert_for_demo(&self, summary: RoomSummary) {
        self.upsert(summary);
    }

    pub(crate) fn remove(&self, key: &RoomKey) {
        if self.rooms.write().unwrap().remove(key).is_some() {
            self.bump();
        }
    }

    pub(crate) fn remove_account(&self, account: &AccountId) {
        let mut rooms = self.rooms.write().unwrap();
        let before = rooms.len();
        rooms.retain(|k, _| &k.account != account);
        let changed = rooms.len() != before;
        drop(rooms);
        if changed {
            self.bump();
        }
    }

    pub fn get(&self, key: &RoomKey) -> Option<RoomSummary> {
        let rooms = self.rooms.read().unwrap();
        let s = rooms.get(key)?;
        let mut s = if s.merged_members.is_empty() { s.clone() } else { fold_merged(s, &rooms) };
        s.shared_with =
            rooms.keys().filter(|k| k.room == key.room && k.account != key.account).map(|k| k.account).collect();
        Some(s)
    }

    /// Sorted, filtered rooms. Order: invites, then most recent activity first; low-priority
    /// rooms sink to the bottom.
    pub fn snapshot(&self, filter: &InboxFilter) -> Vec<RoomSummary> {
        let rooms = self.rooms.read().unwrap();
        let mut by_room: HashMap<&OwnedRoomId, Vec<AccountId>> = HashMap::new();
        for k in rooms.keys() {
            by_room.entry(&k.room).or_default().push(k.account);
        }
        // Beeper merged chats stand in for their member chats.
        let mut merged_into: HashMap<RoomKey, RoomKey> = HashMap::new();
        for r in rooms.values().filter(|r| !r.merged_members.is_empty()) {
            for m in &r.merged_members {
                merged_into.insert(RoomKey::new(r.key.account, m.clone()), r.key.clone());
            }
        }
        let mut out: Vec<RoomSummary> = rooms
            .values()
            .filter(|r| filter.include_merged_members || !merged_into.contains_key(&r.key))
            .map(|r| if r.merged_members.is_empty() { r.clone() } else { fold_merged(r, &rooms) })
            .filter(|r| filter.matches(r))
            .map(|r| {
                let mut r = r;
                r.shared_with = by_room[&r.key.room].iter().copied().filter(|a| *a != r.key.account).collect();
                r.shared_with.sort();
                r
            })
            .collect();
        out.sort_by(|a, b| {
            let rank = |r: &RoomSummary| (r.membership != Membership::Invited, r.is_low_priority);
            rank(a)
                .cmp(&rank(b))
                .then(b.last_activity_ms.cmp(&a.last_activity_ms))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.key.cmp(&b.key))
        });
        out
    }

    pub fn totals(&self) -> UnreadTotals {
        let rooms = self.rooms.read().unwrap();
        let mut t = UnreadTotals::default();
        for r in rooms.values() {
            if r.is_space
                || r.is_bridge_management
                || r.is_beeper_system
                || matches!(r.membership, Membership::Left | Membership::Banned)
            {
                continue;
            }
            let muted = r.notification_mode == Some(crate::rooms::RoomNotificationMode::Mute);
            let acc = t.per_account.entry(r.key.account).or_default();
            if r.membership == Membership::Invited {
                acc.invites += 1;
                t.invites += 1;
                continue;
            }
            if r.has_unread() && !muted {
                acc.rooms += 1;
                t.rooms += 1;
            }
            if !muted {
                acc.notifications += r.unread_notifications;
                t.notifications += r.unread_notifications;
            }
            acc.mentions += r.unread_mentions;
            t.mentions += r.unread_mentions;
        }
        t
    }

    /// Bridged networks of the given accounts (the rail's pinned bridge tray), most rooms
    /// first. Excludes plain Matrix.
    pub fn bridges(&self, accounts: &[AccountId]) -> Vec<NetworkSummary> {
        let mut v = self.networks(Some(accounts));
        v.retain(|n| n.protocol != "matrix");
        v
    }

    /// Distinct networks present, for the filter bar. `"matrix"` = not bridged.
    pub fn networks(&self, accounts: Option<&[AccountId]>) -> Vec<NetworkSummary> {
        let rooms = self.rooms.read().unwrap();
        let mut map: BTreeMap<String, NetworkSummary> = BTreeMap::new();
        let mut seen = HashSet::new();
        for r in rooms.values() {
            if r.is_space
                || r.is_bridge_management
                || r.is_beeper_system
                || accounts.is_some_and(|a| !a.contains(&r.key.account))
            {
                continue;
            }
            if !seen.insert(&r.key) {
                continue;
            }
            let (proto, name, avatar) = match &r.bridge {
                Some(b) => (b.protocol.clone(), b.network_name.clone(), b.network_avatar.clone()),
                None => ("matrix".to_owned(), "Matrix".to_owned(), None),
            };
            let e = map.entry(proto.clone()).or_insert(NetworkSummary {
                protocol: proto,
                name,
                rooms: 0,
                unread_rooms: 0,
                avatar: None,
            });
            if e.avatar.is_none() {
                e.avatar = avatar.filter(|a| a.starts_with("mxc://"));
            }
            e.rooms += 1;
            if r.has_unread() {
                e.unread_rooms += 1;
            }
        }
        let mut v: Vec<_> = map.into_values().collect();
        v.sort_by(|a, b| b.rooms.cmp(&a.rooms).then(a.name.cmp(&b.name)));
        v
    }
}

/// A merged chat's row: unread summed over its members, newest member message as preview,
/// newest member activity for sorting, and the members' networks.
fn fold_merged(union: &RoomSummary, rooms: &HashMap<RoomKey, RoomSummary>) -> RoomSummary {
    let mut out = union.clone();
    for m in &union.merged_members {
        let Some(r) = rooms.get(&RoomKey::new(union.key.account, m.clone())) else { continue };
        out.unread_messages += r.unread_messages;
        out.unread_notifications += r.unread_notifications;
        out.unread_mentions += r.unread_mentions;
        out.is_marked_unread |= r.is_marked_unread;
        if r.last_activity_ms > out.last_activity_ms {
            out.last_activity_ms = r.last_activity_ms;
            out.preview = r.preview.clone().or(out.preview.take());
        }
        if let Some(b) = &r.bridge {
            if !out.merged_networks.iter().any(|n| n.protocol == b.protocol) {
                out.merged_networks.push(b.clone());
            }
        }
    }
    out.is_dm = true;
    out
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::owned_room_id;

    use super::*;
    use crate::bridge::BridgeInfo;

    fn summary(account: AccountId, room: &str, ts: u64) -> RoomSummary {
        RoomSummary {
            key: RoomKey::new(account, OwnedRoomId::try_from(room).unwrap()),
            name: room.into(),
            topic: None,
            avatar_url: None,
            canonical_alias: None,
            membership: Membership::Joined,
            is_dm: false,
            is_space: false,
            is_encrypted: false,
            is_favourite: false,
            is_low_priority: false,
            is_marked_unread: false,
            notification_mode: None,
            unread_messages: 0,
            unread_notifications: 0,
            unread_mentions: 0,
            joined_members: 2,
            last_activity_ms: ts,
            preview: None,
            bridge: None,
            is_bridge_management: false,
            is_beeper_system: false,
            merged_members: vec![],
            merged_networks: vec![],
            parent_spaces: vec![],
            is_note_to_self: false,
            is_archived: false,
            disappearing_ms: None,
            shared_with: vec![],
        }
    }

    #[test]
    fn merges_sorts_and_filters_across_accounts() {
        let inbox = UnifiedInbox::default();
        let beeper = AccountId::new();
        let mxorg = AccountId::new();

        let mut wa = summary(beeper, "!wa:beeper.local", 300);
        wa.bridge = Some(BridgeInfo {
            protocol: "whatsapp".into(),
            network_name: "WhatsApp".into(),
            network_avatar: None,
            channel_id: None,
            channel_name: None,
            bot: None,
            heuristic: false,
            message_request: false,
        });
        wa.unread_notifications = 2;
        inbox.upsert(wa);
        inbox.upsert(summary(mxorg, "!hq:matrix.org", 500));
        let mut shared = summary(beeper, "!hq:matrix.org", 500);
        shared.is_low_priority = true;
        inbox.upsert(shared);
        let mut invite = summary(mxorg, "!inv:matrix.org", 1);
        invite.membership = Membership::Invited;
        inbox.upsert(invite);

        let all = inbox.snapshot(&InboxFilter::default());
        let names: Vec<_> = all.iter().map(|r| (r.key.account, r.name.as_str())).collect();
        assert_eq!(
            names,
            vec![
                (mxorg, "!inv:matrix.org"),
                (mxorg, "!hq:matrix.org"),
                (beeper, "!wa:beeper.local"),
                (beeper, "!hq:matrix.org")
            ]
        );
        assert_eq!(all[1].shared_with, vec![beeper]);

        let wa_only = inbox.snapshot(&InboxFilter { network: Some("whatsapp".into()), ..Default::default() });
        assert_eq!(wa_only.len(), 1);
        let only_mx = inbox.snapshot(&InboxFilter { accounts: Some(vec![mxorg]), ..Default::default() });
        assert_eq!(only_mx.len(), 2);
        let unread = inbox.snapshot(&InboxFilter { unread_only: true, ..Default::default() });
        assert_eq!(unread.len(), 2); // the WhatsApp chat + the invite

        let t = inbox.totals();
        assert_eq!((t.rooms, t.notifications, t.invites), (1, 2, 1));
        assert_eq!(t.per_account[&beeper].notifications, 2);

        let home = inbox.snapshot(&InboxFilter { home: true, ..Default::default() });
        assert!(home.iter().all(|r| r.bridge.is_none()));
        assert_eq!(inbox.bridges(&[beeper]).iter().map(|n| n.protocol.as_str()).collect::<Vec<_>>(), vec!["whatsapp"]);
        let nets = inbox.networks(None);
        assert_eq!(nets.iter().map(|n| n.protocol.as_str()).collect::<Vec<_>>(), vec!["matrix", "whatsapp"]);
    }

    #[test]
    fn merged_chats_replace_members_and_system_rooms_are_hidden() {
        let inbox = UnifiedInbox::default();
        let acc = AccountId::new();
        let bridge = |p: &str| BridgeInfo {
            protocol: p.into(),
            network_name: p.into(),
            network_avatar: None,
            channel_id: None,
            channel_name: None,
            bot: None,
            heuristic: false,
            message_request: false,
        };
        let mut wa = summary(acc, "!wa:x", 10);
        wa.bridge = Some(bridge("whatsapp"));
        wa.unread_notifications = 2;
        let mut sg = summary(acc, "!sg:x", 30);
        sg.bridge = Some(bridge("signal"));
        sg.unread_notifications = 1;
        let mut tabby = summary(acc, "!tabby:x", 1);
        tabby.merged_members = vec![owned_room_id!("!wa:x"), owned_room_id!("!sg:x")];
        let mut notes = summary(acc, "!notes:beeper.local", 5);
        notes.is_beeper_system = true;
        for r in [wa, sg, tabby, notes, summary(acc, "!plain:x", 2)] {
            inbox.upsert(r);
        }

        let all = inbox.snapshot(&InboxFilter::default());
        assert!(!all.iter().any(|r| r.key.room == "!wa:x" || r.key.room == "!sg:x"), "members folded away");
        assert!(!all.iter().any(|r| r.is_beeper_system), "Beeper's own rooms are not listed");
        let t = all.iter().find(|r| r.key.room == "!tabby:x").unwrap();
        assert_eq!(t.unread_notifications, 3);
        assert_eq!(t.last_activity_ms, 30);
        assert_eq!(t.merged_networks.len(), 2);

        let whatsapp = inbox.snapshot(&InboxFilter { network: Some("whatsapp".into()), ..Default::default() });
        assert_eq!(whatsapp.iter().map(|r| r.key.room.as_str()).collect::<Vec<_>>(), vec!["!tabby:x"]);

        let home = inbox.snapshot(&InboxFilter { home: true, ..Default::default() });
        assert_eq!(home.iter().map(|r| r.key.room.as_str()).collect::<Vec<_>>(), vec!["!plain:x"]);
        let system = inbox.snapshot(&InboxFilter { beeper_system: true, ..Default::default() });
        assert_eq!(system.iter().map(|r| r.key.room.as_str()).collect::<Vec<_>>(), vec!["!notes:beeper.local"]);
        assert_eq!(inbox.get(&RoomKey::new(acc, owned_room_id!("!tabby:x"))).unwrap().unread_notifications, 3);
    }

    #[test]
    fn emits_read_when_notifications_clear() {
        let inbox = UnifiedInbox::default();
        let mut rx = inbox.subscribe_read();
        let acc = AccountId::new();
        let mut s = summary(acc, "!a:x", 1);
        s.unread_notifications = 3;
        inbox.upsert(s.clone());
        s.unread_notifications = 0;
        inbox.upsert(s);
        assert_eq!(rx.try_recv().unwrap().0.room, owned_room_id!("!a:x"));
        inbox.remove_account(&acc);
        assert!(inbox.snapshot(&InboxFilter::default()).is_empty());
    }
}
