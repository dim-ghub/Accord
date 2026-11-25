//! Account-qualified room identity and the flat summary the room list / inbox renders.

use std::fmt;

use matrix_sdk::{
    ruma::{
        events::{room::message::MessageType, AnySyncMessageLikeEvent, AnySyncTimelineEvent, StateEventType},
        OwnedRoomId,
    },
    Room, RoomState,
};
use serde::{Deserialize, Serialize};

use accord_store::AccountId;

use crate::bridge::{self, BridgeInfo};

/// A room *as seen by one account*. The same Matrix room joined from two accounts is two keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RoomKey {
    pub account: AccountId,
    pub room: OwnedRoomId,
}

impl RoomKey {
    pub fn new(account: AccountId, room: OwnedRoomId) -> Self {
        Self { account, room }
    }
}

impl fmt::Display for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.account, self.room)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Membership {
    Joined,
    Invited,
    Knocked,
    Left,
    Banned,
}

impl From<RoomState> for Membership {
    fn from(s: RoomState) -> Self {
        match s {
            RoomState::Joined => Self::Joined,
            RoomState::Invited => Self::Invited,
            RoomState::Knocked => Self::Knocked,
            RoomState::Left => Self::Left,
            RoomState::Banned => Self::Banned,
        }
    }
}

/// Short text for the room list ("Alice: see you tomorrow").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePreview {
    pub event_id: Option<String>,
    pub sender: String,
    pub sender_name: Option<String>,
    pub body: String,
    pub timestamp_ms: u64,
}

/// Per-room notification mode, as stored in the account's push rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RoomNotificationMode {
    #[default]
    AllMessages,
    MentionsAndKeywordsOnly,
    Mute,
}

impl From<matrix_sdk::notification_settings::RoomNotificationMode> for RoomNotificationMode {
    fn from(m: matrix_sdk::notification_settings::RoomNotificationMode) -> Self {
        use matrix_sdk::notification_settings::RoomNotificationMode as M;
        match m {
            M::AllMessages => Self::AllMessages,
            M::MentionsAndKeywordsOnly => Self::MentionsAndKeywordsOnly,
            M::Mute => Self::Mute,
        }
    }
}

impl From<RoomNotificationMode> for matrix_sdk::notification_settings::RoomNotificationMode {
    fn from(m: RoomNotificationMode) -> Self {
        match m {
            RoomNotificationMode::AllMessages => Self::AllMessages,
            RoomNotificationMode::MentionsAndKeywordsOnly => Self::MentionsAndKeywordsOnly,
            RoomNotificationMode::Mute => Self::Mute,
        }
    }
}

/// Everything a room-list row needs, computed off the UI thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomSummary {
    pub key: RoomKey,
    pub name: String,
    pub topic: Option<String>,
    pub avatar_url: Option<String>,
    pub canonical_alias: Option<String>,
    pub membership: Membership,
    pub is_dm: bool,
    pub is_space: bool,
    pub is_encrypted: bool,
    pub is_favourite: bool,
    pub is_low_priority: bool,
    pub is_marked_unread: bool,
    pub notification_mode: Option<RoomNotificationMode>,
    pub unread_messages: u64,
    pub unread_notifications: u64,
    pub unread_mentions: u64,
    pub joined_members: u64,
    /// Milliseconds since epoch of the last activity, for sorting.
    pub last_activity_ms: u64,
    pub preview: Option<MessagePreview>,
    pub bridge: Option<BridgeInfo>,
    /// Bridge bot / login rooms; hidden from the inbox by default.
    pub is_bridge_management: bool,
    /// Rooms Beeper creates for itself (Note to self, Reminders, Bookmarks, Updates, Blasts,
    /// Removed messages, Help, …). Not chats: excluded from lists, counts and notifications.
    pub is_beeper_system: bool,
    /// Beeper merged chat (`com.beeper.union`): the member chats it combines, oldest first.
    /// Non-empty means this row stands for one person across several networks.
    pub merged_members: Vec<OwnedRoomId>,
    /// Networks of the merged chat's members (filled in by the inbox).
    pub merged_networks: Vec<BridgeInfo>,
    /// Direct parent spaces (as known by this account).
    pub parent_spaces: Vec<OwnedRoomId>,
    /// Beeper's "Note to self".
    pub is_note_to_self: bool,
    /// Archived in Beeper (hidden until something new arrives).
    pub is_archived: bool,
    /// Beeper disappearing-messages timer, in milliseconds.
    pub disappearing_ms: Option<u64>,
    /// Other accounts that are also in this exact room.
    pub shared_with: Vec<AccountId>,
}

impl RoomSummary {
    pub fn has_unread(&self) -> bool {
        self.unread_messages > 0 || self.unread_notifications > 0 || self.is_marked_unread
    }
}

/// Extract a one-line preview from a timeline event, if it is something worth previewing.
pub(crate) fn preview_from_event(ev: &AnySyncTimelineEvent) -> Option<MessagePreview> {
    let AnySyncTimelineEvent::MessageLike(msg) = ev else { return None };
    let body = match msg {
        AnySyncMessageLikeEvent::RoomMessage(m) => {
            let m = m.as_original()?;
            if m.content
                .relates_to
                .as_ref()
                .is_some_and(|r| matches!(r, matrix_sdk::ruma::events::room::message::Relation::Replacement(_)))
            {
                return None; // edits don't move the preview
            }
            message_body(&m.content.msgtype)
        }
        AnySyncMessageLikeEvent::RoomEncrypted(_) => "🔒 Encrypted message".to_owned(),
        AnySyncMessageLikeEvent::Sticker(s) => format!("Sticker: {}", s.as_original()?.content.body),
        AnySyncMessageLikeEvent::UnstablePollStart(_) => "📊 Poll".to_owned(),
        _ => return None,
    };
    Some(MessagePreview {
        event_id: Some(ev.event_id().to_string()),
        sender: ev.sender().to_string(),
        sender_name: None,
        body,
        timestamp_ms: u64::from(ev.origin_server_ts().0),
    })
}

pub fn message_body(msgtype: &MessageType) -> String {
    let s = match msgtype {
        MessageType::Text(t) => t.body.clone(),
        MessageType::Notice(n) => n.body.clone(),
        MessageType::Emote(e) => format!("* {}", e.body),
        MessageType::Image(_) => "🖼 Image".into(),
        MessageType::Video(_) => "🎞 Video".into(),
        MessageType::Audio(a) if a.voice.is_some() => "🎤 Voice message".into(),
        MessageType::Audio(_) => "🎵 Audio".into(),
        MessageType::File(f) => format!("📎 {}", f.body),
        MessageType::Location(_) => "📍 Location".into(),
        other => other.body().to_owned(),
    };
    let first_line = s.lines().next().unwrap_or_default();
    let mut out: String = first_line.chars().take(200).collect();
    if first_line.chars().count() > 200 {
        out.push('…');
    }
    out
}

/// Read bridge info from local state. Returns `None` when absent locally (sliding sync does not
/// always deliver custom state; see `Account::probe_bridge`).
pub(crate) async fn local_bridge_info(room: &Room) -> Option<BridgeInfo> {
    for ty in bridge::BRIDGE_EVENT_TYPES {
        let Ok(events) = room.get_state_events(StateEventType::from(ty)).await else { continue };
        for raw in events {
            let json = match &raw {
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(r) => r.json().get(),
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(r) => r.json().get(),
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { continue };
            if let Some(info) = v.get("content").and_then(bridge::parse_bridge_content) {
                return Some(info);
            }
        }
    }
    None
}

/// Room type (in `m.room.create`) of a Beeper merged chat.
pub const BEEPER_UNION_TYPE: &str = "com.beeper.union";

/// Well-known local parts of Beeper's own rooms on `beeper.local`.
const BEEPER_SYSTEM_ROOMS: &[&str] =
    &["reminders", "removed-messages", "updates", "bookmarks", "blasts", "transcriptions", "help", "transactions"];

/// Beeper's "Note to self" chat: shown as a real chat, unlike its other own rooms.
const BEEPER_NOTE_ROOMS: &[&str] = &["note-to-self", "notes"];

fn raw_state_json(raw: &matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState) -> Option<serde_json::Value> {
    let json = match raw {
        matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(r) => r.json().get(),
        matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(r) => r.json().get(),
    };
    serde_json::from_str(json).ok()
}

async fn has_state(room: &Room, ty: &str) -> bool {
    room.get_state_events(StateEventType::from(ty)).await.is_ok_and(|v| !v.is_empty())
}

/// A DM that is not listed in `m.direct`. Beeper (and some other clients) do not always record
/// their DMs there, so a private two-person room counts too: exactly two active members (joined
/// or invited), not a space, and no published address.
/// The other person's avatar in a DM: from the room's heroes, else (small rooms) its members.
/// Ourselves and bridge bots (service members) don't count.
async fn dm_avatar(room: &Room) -> Option<String> {
    let me = room.own_user_id().to_owned();
    let service: Vec<matrix_sdk::ruma::OwnedUserId> = room.service_members().into_iter().flatten().collect();
    let other = |u: &matrix_sdk::ruma::UserId| u != me && !service.iter().any(|s| s == u);
    if let Some(url) = room.heroes().await.into_iter().filter(|h| other(&h.user_id)).find_map(|h| h.avatar_url) {
        return Some(url.to_string());
    }
    if room.joined_members_count() > 3 {
        return None;
    }
    let members = room.members_no_sync(matrix_sdk::RoomMemberships::ACTIVE).await.ok()?;
    members.iter().filter(|m| other(m.user_id())).find_map(|m| m.avatar_url().map(|u| u.to_string()))
}

/// A small room where everyone else is a bridge bot (a bridge's login / management room),
/// judged from the members we have locally. Portal rooms (with a channel) never are.
async fn only_bots(room: &Room, bridge: Option<&BridgeInfo>) -> bool {
    if bridge.is_some_and(|b| b.channel_id.is_some()) {
        return false;
    }
    let me = room.own_user_id();
    let Ok(members) = room.members_no_sync(matrix_sdk::RoomMemberships::ACTIVE).await else { return false };
    let others: Vec<_> = members.iter().filter(|m| m.user_id() != me).collect();
    !others.is_empty()
        && others.iter().all(|m| {
            let id = m.user_id().as_str();
            bridge::guess_from_user_id(id).is_some_and(|b| b.bot.is_some())
                || bridge.and_then(|b| b.bot.as_deref()) == Some(id)
        })
}

fn looks_like_dm(room: &Room) -> bool {
    !room.is_space() && room.canonical_alias().is_none() && room.active_members_count() == 2
}

/// Beeper marks the rooms it manages with `com.beeper.managed`; several also have fixed IDs on
/// `beeper.local`. "Note to self" is excluded: it is a chat.
pub(crate) async fn is_beeper_system_room(room: &Room) -> bool {
    if is_note_to_self(room).await {
        return false;
    }
    let fixed = beeper_local(room).is_some_and(|local| BEEPER_SYSTEM_ROOMS.contains(&local));
    fixed || has_state(room, "com.beeper.managed").await
}

fn beeper_local(room: &Room) -> Option<&str> {
    room.room_id().as_str().strip_prefix('!').and_then(|r| r.strip_suffix(":beeper.local"))
}

pub(crate) async fn is_note_to_self(room: &Room) -> bool {
    beeper_local(room).is_some_and(|l| BEEPER_NOTE_ROOMS.contains(&l))
        || has_state(room, "com.beeper.rooms.note_to_self").await
}

/// Beeper's archive marker (`com.beeper.inbox.done` room account data): the chat is archived
/// until something newer than `at_ts` arrives.
async fn archived_at(room: &Room) -> Option<u64> {
    use matrix_sdk::ruma::events::RoomAccountDataEventType;
    let raw = room.account_data(RoomAccountDataEventType::from("com.beeper.inbox.done")).await.ok()??;
    let v: serde_json::Value = raw.deserialize_as().ok()?;
    v.get("content")?.get("at_ts")?.as_u64().filter(|t| *t > 0)
}

/// Beeper's disappearing-messages timer (`com.beeper.disappearing_timer` state), in ms.
async fn disappearing_ms(room: &Room) -> Option<u64> {
    let events = room.get_state_events(StateEventType::from("com.beeper.disappearing_timer")).await.ok()?;
    let v = events.iter().find_map(raw_state_json)?;
    v.get("content")?.get("timer")?.as_u64().filter(|t| *t > 0)
}

/// Member chats of a merged chat: its `m.space.child` entries with a non-empty `via`,
/// in the order they were added.
async fn merged_member_ids(room: &Room) -> Vec<OwnedRoomId> {
    let Ok(events) = room.get_state_events(StateEventType::SpaceChild).await else { return Vec::new() };
    let mut members: Vec<(u64, OwnedRoomId)> = events
        .iter()
        .filter_map(raw_state_json)
        .filter(|v| {
            v.get("content").and_then(|c| c.get("via")).and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty())
        })
        .filter_map(|v| {
            let id = OwnedRoomId::try_from(v.get("state_key")?.as_str()?).ok()?;
            Some((v.get("origin_server_ts").and_then(|t| t.as_u64()).unwrap_or(0), id))
        })
        .collect();
    members.sort();
    members.into_iter().map(|(_, id)| id).collect()
}

/// Inputs that come from Accord's own caches rather than the SDK room.
#[derive(Default, Clone)]
pub(crate) struct SummaryExtras {
    pub preview: Option<MessagePreview>,
    pub bridge: Option<BridgeInfo>,
    pub parent_spaces: Vec<OwnedRoomId>,
    pub notification_mode: Option<RoomNotificationMode>,
    pub beeper: bool,
}

pub(crate) async fn compute_summary(account: AccountId, room: &Room, extras: SummaryExtras) -> RoomSummary {
    let name = room.display_name().await.map(|n| n.to_string()).unwrap_or_else(|_| room.room_id().to_string());
    let counts = room.unread_notification_counts();
    let heroes: Vec<String> = room.heroes().await.iter().map(|h| h.user_id.to_string()).collect();

    // Preview: our own cache (newest live event) wins, then the SDK's latest event.
    let mut preview = extras.preview;
    if preview.is_none() {
        if let matrix_sdk::latest_events::LatestEventValue::Remote(ev) = room.latest_event() {
            if let Ok(ev) = ev.raw().deserialize() {
                preview = preview_from_event(&ev);
            }
        }
    }
    if let Some(p) = preview.as_mut() {
        if p.sender_name.is_none() {
            if let Ok(uid) = matrix_sdk::ruma::UserId::parse(&p.sender) {
                if let Ok(Some(m)) = room.get_member_no_sync(&uid).await {
                    p.sender_name = m.display_name().map(ToOwned::to_owned);
                }
            }
        }
    }

    let bridge = extras.bridge.or_else(|| {
        if extras.beeper {
            heroes.iter().find_map(|h| bridge::guess_from_user_id(h))
        } else {
            None
        }
    });
    // Bridged rooms without an explicit name: name them after the remote participants,
    // ignoring bridge bots and ourselves (see `bridge::bridged_room_name`).
    let mut bridged_one_to_one = false;
    let name = if bridge.is_some() && room.name().is_none() && room.canonical_alias().is_none() {
        let service: Vec<String> = room.service_members().into_iter().flatten().map(|u| u.to_string()).collect();
        let mut participants: Vec<(String, Option<String>)> =
            room.heroes().await.into_iter().map(|h| (h.user_id.to_string(), h.display_name)).collect();
        // Small rooms only: member lists of big bridged channels are expensive to load each time.
        let small = room.joined_members_count() <= 20;
        if let Some(Ok(members)) =
            if small { Some(room.members_no_sync(matrix_sdk::RoomMemberships::ACTIVE).await) } else { None }
        {
            participants
                .extend(members.iter().map(|m| (m.user_id().to_string(), m.display_name().map(ToOwned::to_owned))));
        }
        let own = room.own_user_id().as_str();
        bridged_one_to_one = bridge::bridged_participants(&participants, own, bridge.as_ref(), &service).len() == 1;
        let named = bridge::bridged_room_name(&participants, own, bridge.as_ref(), &service).unwrap_or(name);
        // Still a bare user ID (no member names loaded): the last sender's name is better.
        match preview.as_ref().and_then(|p| p.sender_name.clone()) {
            Some(sender) if bridged_one_to_one && named.starts_with('@') && !sender.starts_with('@') => sender,
            _ => named,
        }
    } else {
        name
    };
    let joined_members = room.joined_members_count();
    let is_bridge_management = bridge::is_management_room(bridge.as_ref(), joined_members, &heroes)
        || bridge.as_ref().is_some_and(|b| bridge::is_login_id(&b.protocol) || bridge::is_login_id(&b.network_name))
        || (extras.beeper && joined_members <= 3 && only_bots(room, bridge.as_ref()).await);

    let last_activity_ms = preview
        .as_ref()
        .map(|p| p.timestamp_ms)
        .into_iter()
        .chain(room.latest_event_timestamp().map(|t| u64::from(t.0)))
        .max()
        .unwrap_or(0);

    let note_to_self = extras.beeper && is_note_to_self(room).await;
    let is_dm = note_to_self || bridged_one_to_one || room.is_direct().await.unwrap_or(false) || looks_like_dm(room);
    // DMs without a picture of their own show the other person's.
    let avatar_url = match room.avatar_url() {
        Some(u) => Some(u.to_string()),
        None if is_dm && !note_to_self => dm_avatar(room).await,
        None => None,
    };
    let name = if note_to_self { "Note to self".to_owned() } else { name };
    // Archived until something newer than the archive mark arrives.
    let archived = extras.beeper && archived_at(room).await.is_some_and(|at| at >= last_activity_ms);
    RoomSummary {
        key: RoomKey::new(account, room.room_id().to_owned()),
        name,
        topic: room.topic(),
        avatar_url,
        canonical_alias: room.canonical_alias().map(|a| a.to_string()),
        membership: room.state().into(),
        is_dm,
        is_space: room.is_space(),
        is_encrypted: room.encryption_state().is_encrypted(),
        is_favourite: room.is_favourite(),
        is_low_priority: room.is_low_priority(),
        is_marked_unread: room.is_marked_unread(),
        notification_mode: extras.notification_mode,
        unread_messages: room.num_unread_messages(),
        unread_notifications: counts.notification_count.max(room.num_unread_notifications()),
        unread_mentions: counts.highlight_count.max(room.num_unread_mentions()),
        joined_members,
        last_activity_ms,
        preview,
        bridge,
        is_bridge_management,
        is_beeper_system: extras.beeper && is_beeper_system_room(room).await,
        merged_members: if room.room_type().is_some_and(|t| t.to_string() == BEEPER_UNION_TYPE) {
            merged_member_ids(room).await
        } else {
            Vec::new()
        },
        merged_networks: Vec::new(),
        parent_spaces: extras.parent_spaces,
        shared_with: Vec::new(),
        is_note_to_self: note_to_self,
        is_archived: archived,
        disappearing_ms: if extras.beeper { disappearing_ms(room).await } else { None },
    }
}
