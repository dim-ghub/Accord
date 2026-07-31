//! Cross-account notification routing.
//!
//! ```text
//! Account A handler ─┐                        ┌─► NotificationSink (OS: libnotify / Android)
//! Account B handler ─┼─► NotificationRouter ──┤
//! Push (app closed) ─┘   policy → coalesce →  └─► in-app broadcast
//!                        dedupe → group
//! ```
//!
//! * **Policy**: the account's server push rules already decided "notify"; on top of that we
//!   apply the per-account override, global Do-Not-Disturb and "room is open on screen".
//! * **Dedupe**: both accounts can be in the same room. Notifications are held for a short
//!   coalescing window keyed by event id; if another account reports the same event, the
//!   stronger reason wins (mention > DM > plain), ties go to account rail order.
//! * **Grouping**: one OS notification per room key, carrying the last few messages, replaced
//!   on each new message and dismissed when the room is read anywhere.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, RwLock, Weak},
    time::Duration,
};

use eyeball::SharedObservable;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use accord_store::{AccountId, NotificationOverride};

use crate::rooms::RoomKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationKind {
    Message,
    Invite,
    Call,
    Reaction,
}

/// One event an account decided is notification-worthy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncomingNotification {
    pub key: RoomKey,
    pub event_id: String,
    pub sender: String,
    pub sender_name: Option<String>,
    pub sender_avatar: Option<String>,
    pub room_name: String,
    pub room_avatar: Option<String>,
    pub body: String,
    pub kind: NotificationKind,
    pub is_dm: bool,
    /// Push rule `highlight` tweak (mention / keyword).
    pub is_highlight: bool,
    /// Push rule `sound` tweak.
    pub sound: bool,
    pub timestamp_ms: u64,
    /// Bridge network name, e.g. "WhatsApp".
    pub network: Option<String>,
}

impl IncomingNotification {
    fn strength(&self) -> u8 {
        match (self.is_highlight, self.kind == NotificationKind::Invite, self.is_dm) {
            (true, _, _) => 3,
            (_, true, _) => 2,
            (_, _, true) => 1,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationLine {
    pub event_id: String,
    pub sender_name: String,
    pub sender_avatar: Option<String>,
    pub body: String,
    pub timestamp_ms: u64,
}

/// What the platform layer shows. One per room key; `id` is stable so platforms can replace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayNotification {
    pub id: u32,
    pub key: RoomKey,
    pub account_label: String,
    pub account_color: u32,
    pub title: String,
    pub room_avatar: Option<String>,
    /// Oldest first, at most [`NotificationRouter::MAX_LINES`].
    pub lines: Vec<NotificationLine>,
    pub kind: NotificationKind,
    pub is_dm: bool,
    pub is_highlight: bool,
    pub sound: bool,
    pub network: Option<String>,
}

impl DisplayNotification {
    /// "via Beeper · WhatsApp"
    pub fn subtitle(&self) -> String {
        match &self.network {
            Some(n) => format!("via {} · {}", self.account_label, n),
            None => format!("via {}", self.account_label),
        }
    }
}

/// Implemented by `accord-notify` (Linux D-Bus, Android bridge) and by tests.
pub trait NotificationSink: Send + Sync + 'static {
    fn show(&self, n: &DisplayNotification);
    fn dismiss(&self, key: &RoomKey, id: u32);
}

/// What the user did with a notification. Fed back via `AccountManager::handle_notification_response`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NotificationResponse {
    Open(RoomKey),
    MarkRead(RoomKey),
    Reply { key: RoomKey, text: String, in_reply_to: Option<String> },
    Dismissed(RoomKey),
}

#[derive(Debug, Clone)]
pub(crate) struct AccountPolicy {
    pub label: String,
    pub color: u32,
    pub order: u32,
    pub override_: NotificationOverride,
    pub enabled: bool,
}

#[derive(Default)]
struct RouterState {
    seen: VecDeque<String>,
    seen_set: HashSet<String>,
    pending: HashMap<String, IncomingNotification>,
    per_room: HashMap<RoomKey, (DisplayNotification, Vec<NotificationLine>)>,
    ids: HashMap<RoomKey, u32>,
    next_id: u32,
}

impl RouterState {
    const SEEN_CAP: usize = 4096;

    fn mark_seen(&mut self, ev: &str) {
        if self.seen_set.insert(ev.to_owned()) {
            self.seen.push_back(ev.to_owned());
            if self.seen.len() > Self::SEEN_CAP {
                if let Some(old) = self.seen.pop_front() {
                    self.seen_set.remove(&old);
                }
            }
        }
    }
}

pub struct NotificationRouter {
    state: Mutex<RouterState>,
    sink: RwLock<Option<Arc<dyn NotificationSink>>>,
    policies: RwLock<HashMap<AccountId, AccountPolicy>>,
    dnd: SharedObservable<bool>,
    focused: RwLock<Option<RoomKey>>,
    coalesce: Duration,
    events: broadcast::Sender<DisplayNotification>,
    me: Weak<Self>,
}

impl NotificationRouter {
    pub const MAX_LINES: usize = 6;

    pub(crate) fn new(coalesce: Duration) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            state: Default::default(),
            sink: Default::default(),
            policies: Default::default(),
            dnd: SharedObservable::new(false),
            focused: Default::default(),
            coalesce,
            events: broadcast::channel(64).0,
            me: me.clone(),
        })
    }

    pub fn set_sink(&self, sink: Option<Arc<dyn NotificationSink>>) {
        *self.sink.write().unwrap() = sink;
    }

    /// Global Do-Not-Disturb. Unread counts keep updating; nothing pops up.
    pub fn set_do_not_disturb(&self, on: bool) {
        self.dnd.set(on);
    }

    pub fn do_not_disturb(&self) -> bool {
        self.dnd.get()
    }

    /// The UI calls this with the room currently visible in a focused window (or `None`).
    /// Notifications for that Matrix room are suppressed, whichever account they come from,
    /// and any existing notification for it is dismissed.
    pub fn set_focused_room(&self, key: Option<RoomKey>) {
        *self.focused.write().unwrap() = key.clone();
        if let Some(k) = key {
            self.room_read(&k);
        }
    }

    /// In-app stream of everything shown (for toasts / an in-app notification centre).
    pub fn subscribe(&self) -> broadcast::Receiver<DisplayNotification> {
        self.events.subscribe()
    }

    pub(crate) fn set_policy(&self, account: AccountId, policy: AccountPolicy) {
        self.policies.write().unwrap().insert(account, policy);
    }

    pub(crate) fn remove_account(&self, account: &AccountId) {
        self.policies.write().unwrap().remove(account);
        let keys: Vec<RoomKey> =
            self.state.lock().unwrap().per_room.keys().filter(|k| &k.account == account).cloned().collect();
        for k in keys {
            self.room_read(&k);
        }
    }

    fn passes_policy(&self, n: &IncomingNotification) -> bool {
        if self.dnd.get() {
            return false;
        }
        if self.focused.read().unwrap().as_ref().is_some_and(|f| f.room == n.key.room) {
            return false;
        }
        let policies = self.policies.read().unwrap();
        let Some(p) = policies.get(&n.key.account) else { return false };
        if !p.enabled {
            return false;
        }
        match p.override_ {
            NotificationOverride::Default => true,
            NotificationOverride::MentionsOnly => n.is_highlight || n.kind == NotificationKind::Invite,
            NotificationOverride::Off => false,
        }
    }

    fn order_of(&self, a: &AccountId) -> u32 {
        self.policies.read().unwrap().get(a).map(|p| p.order).unwrap_or(u32::MAX)
    }

    /// Entry point for every account's notification handler and for push.
    pub fn submit(&self, n: IncomingNotification) {
        if !self.passes_policy(&n) {
            return;
        }
        let mut st = self.state.lock().unwrap();
        if st.seen_set.contains(&n.event_id) {
            return;
        }
        if let Some(existing) = st.pending.get_mut(&n.event_id) {
            let better = n.strength() > existing.strength()
                || (n.strength() == existing.strength()
                    && self.order_of(&n.key.account) < self.order_of(&existing.key.account));
            if better {
                *existing = n;
            }
            return;
        }
        let ev = n.event_id.clone();
        st.pending.insert(ev.clone(), n);
        drop(st);

        if self.coalesce.is_zero() {
            self.flush(&ev);
            return;
        }
        let me = self.me.clone();
        let delay = self.coalesce;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(me) = me.upgrade() {
                me.flush(&ev);
            }
        });
    }

    fn flush(&self, event_id: &str) {
        let mut st = self.state.lock().unwrap();
        let Some(n) = st.pending.remove(event_id) else { return };
        st.mark_seen(event_id);
        // Re-check: the room may have been opened during the coalescing window.
        if !self.passes_policy(&n) {
            return;
        }
        let Some(policy) = self.policies.read().unwrap().get(&n.key.account).cloned() else { return };
        let id = match st.ids.get(&n.key) {
            Some(id) => *id,
            None => {
                st.next_id = st.next_id.wrapping_add(1).max(1);
                let id = st.next_id;
                st.ids.insert(n.key.clone(), id);
                id
            }
        };
        let line = NotificationLine {
            event_id: n.event_id.clone(),
            sender_name: n.sender_name.clone().unwrap_or_else(|| n.sender.clone()),
            sender_avatar: n.sender_avatar.clone(),
            body: n.body.clone(),
            timestamp_ms: n.timestamp_ms,
        };
        let entry = st.per_room.entry(n.key.clone()).or_insert_with(|| {
            (
                DisplayNotification {
                    id,
                    key: n.key.clone(),
                    account_label: String::new(),
                    account_color: 0,
                    title: String::new(),
                    room_avatar: None,
                    lines: vec![],
                    kind: n.kind,
                    is_dm: n.is_dm,
                    is_highlight: false,
                    sound: false,
                    network: None,
                },
                Vec::new(),
            )
        });
        entry.1.push(line);
        if entry.1.len() > Self::MAX_LINES {
            let drop_n = entry.1.len() - Self::MAX_LINES;
            entry.1.drain(..drop_n);
        }
        let d = &mut entry.0;
        d.account_label = policy.label;
        d.account_color = policy.color;
        d.title = n.room_name.clone();
        d.room_avatar = n.room_avatar.clone();
        d.lines = entry.1.clone();
        d.kind = n.kind;
        d.is_dm = n.is_dm;
        d.is_highlight |= n.is_highlight;
        d.sound = n.sound;
        d.network = n.network.clone();
        let display = d.clone();
        drop(st);

        if let Some(sink) = self.sink.read().unwrap().clone() {
            sink.show(&display);
        }
        let _ = self.events.send(display);
    }

    /// The room was read (here, or on another device). Clears its notification.
    pub fn room_read(&self, key: &RoomKey) {
        let mut st = self.state.lock().unwrap();
        let Some((d, _)) = st.per_room.remove(key) else { return };
        drop(st);
        if let Some(sink) = self.sink.read().unwrap().clone() {
            sink.dismiss(key, d.id);
        }
    }

    /// Currently displayed notifications (e.g. to rebuild state after the sink restarts).
    pub fn active(&self) -> Vec<DisplayNotification> {
        self.state.lock().unwrap().per_room.values().map(|(d, _)| d.clone()).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use matrix_sdk::ruma::OwnedRoomId;

    use super::*;

    #[derive(Default)]
    pub(crate) struct RecordingSink {
        pub shown: Mutex<Vec<DisplayNotification>>,
        pub dismissed: Mutex<Vec<(RoomKey, u32)>>,
    }

    impl NotificationSink for RecordingSink {
        fn show(&self, n: &DisplayNotification) {
            self.shown.lock().unwrap().push(n.clone());
        }
        fn dismiss(&self, key: &RoomKey, id: u32) {
            self.dismissed.lock().unwrap().push((key.clone(), id));
        }
    }

    fn policy(label: &str, order: u32) -> AccountPolicy {
        AccountPolicy { label: label.into(), color: 0, order, override_: NotificationOverride::Default, enabled: true }
    }

    fn notif(account: AccountId, room: &str, ev: &str, highlight: bool) -> IncomingNotification {
        IncomingNotification {
            key: RoomKey::new(account, OwnedRoomId::try_from(room).unwrap()),
            event_id: ev.into(),
            sender: "@bob:x".into(),
            sender_name: Some("Bob".into()),
            sender_avatar: None,
            room_name: "Room".into(),
            room_avatar: None,
            body: format!("body {ev}"),
            kind: NotificationKind::Message,
            is_dm: false,
            is_highlight: highlight,
            sound: true,
            timestamp_ms: 1,
            network: None,
        }
    }

    fn setup() -> (Arc<NotificationRouter>, Arc<RecordingSink>, AccountId, AccountId) {
        let r = NotificationRouter::new(Duration::from_millis(500));
        let sink = Arc::new(RecordingSink::default());
        r.set_sink(Some(sink.clone()));
        let (a, b) = (AccountId::new(), AccountId::new());
        r.set_policy(a, policy("Beeper", 0));
        r.set_policy(b, policy("matrix.org", 1));
        (r, sink, a, b)
    }

    #[tokio::test(start_paused = true)]
    async fn dedupes_shared_room_and_prefers_mention() {
        let (r, sink, a, b) = setup();
        r.submit(notif(a, "!shared:x", "$1", false));
        r.submit(notif(b, "!shared:x", "$1", true));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let shown = sink.shown.lock().unwrap().clone();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].key.account, b, "mention from matrix.org account wins");
        assert_eq!(shown[0].account_label, "matrix.org");
        // A late duplicate is ignored.
        r.submit(notif(a, "!shared:x", "$1", true));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(sink.shown.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn tie_goes_to_rail_order_and_groups_per_room() {
        let (r, sink, a, b) = setup();
        r.submit(notif(b, "!shared:x", "$1", false));
        r.submit(notif(a, "!shared:x", "$1", false));
        tokio::time::sleep(Duration::from_secs(1)).await;
        r.submit(notif(a, "!shared:x", "$2", false));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let shown = sink.shown.lock().unwrap().clone();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].key.account, a);
        assert_eq!(shown[1].id, shown[0].id, "same room → same notification id (replace)");
        assert_eq!(shown[1].lines.len(), 2);
        r.room_read(&shown[1].key);
        assert_eq!(sink.dismissed.lock().unwrap().len(), 1);
        assert!(r.active().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn policy_focus_and_dnd() {
        let (r, sink, a, b) = setup();
        r.set_policy(a, AccountPolicy { override_: NotificationOverride::MentionsOnly, ..policy("Beeper", 0) });
        r.submit(notif(a, "!a:x", "$plain", false));
        r.submit(notif(a, "!a:x", "$mention", true));
        r.set_focused_room(Some(RoomKey::new(a, OwnedRoomId::try_from("!focus:x").unwrap())));
        r.submit(notif(b, "!focus:x", "$focused-other-account", true));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            sink.shown.lock().unwrap().iter().map(|d| d.lines[0].event_id.clone()).collect::<Vec<_>>(),
            vec!["$mention"]
        );
        r.set_do_not_disturb(true);
        r.submit(notif(b, "!b:x", "$dnd", true));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(sink.shown.lock().unwrap().len(), 1);
    }
}
