//! Sample data for screenshots and UI work without a homeserver (`ACCORD_DEMO=1`).

use accord_core::{
    bridge::BridgeInfo, matrix_sdk::ruma::OwnedRoomId, AccountId, AccountManager, Membership, MessagePreview, RoomKey,
    RoomSummary,
};

fn room(
    account: AccountId,
    id: &str,
    name: &str,
    dm: bool,
    unread: u64,
    net: Option<(&str, &str)>,
    ts: u64,
) -> RoomSummary {
    RoomSummary {
        key: RoomKey::new(account, OwnedRoomId::try_from(id).unwrap()),
        name: name.into(),
        topic: None,
        avatar_url: None,
        canonical_alias: None,
        membership: Membership::Joined,
        is_dm: dm,
        is_space: false,
        is_encrypted: true,
        is_favourite: false,
        is_low_priority: false,
        is_marked_unread: false,
        notification_mode: None,
        unread_messages: unread,
        unread_notifications: unread,
        unread_mentions: 0,
        joined_members: if dm { 2 } else { 6 },
        last_activity_ms: ts,
        preview: Some(MessagePreview {
            event_id: None,
            sender: "@x:y".into(),
            sender_name: None,
            body: "…".into(),
            timestamp_ms: ts,
        }),
        bridge: net.map(|(p, n)| BridgeInfo {
            protocol: p.into(),
            network_name: n.into(),
            network_avatar: None,
            channel_id: None,
            channel_name: None,
            bot: None,
            heuristic: false,
            message_request: false,
        }),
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

/// Sample accounts for the demo (they are not signed in; only the UI sees them).
pub static ACCOUNTS: std::sync::OnceLock<Vec<accord_core::AccountSummary>> = std::sync::OnceLock::new();

fn account(
    id: AccountId,
    user: &str,
    kind: accord_core::AccountKind,
    name: &str,
    color: u32,
) -> accord_core::AccountSummary {
    let mut meta = accord_store::AccountMeta::new(user, "https://example.invalid", kind);
    meta.id = id;
    meta.color = color;
    accord_core::AccountSummary {
        meta,
        state: accord_core::AccountState::Syncing,
        sync_mode: None,
        display_name: Some(name.to_owned()),
        avatar_url: None,
    }
}

pub fn fill(mgr: &AccountManager) {
    let (b, m) = (AccountId::new(), AccountId::new());
    let _ = ACCOUNTS.set(vec![
        account(b, "@sam:beeper.com", accord_core::AccountKind::Beeper, "Sam", 0xFF9C8CFF),
        account(m, "@sam:matrix.org", accord_core::AccountKind::Generic, "Sam", 0xFF5BC0EB),
    ]);
    let inbox = mgr.inbox();
    let wa = Some(("whatsapp", "WhatsApp"));
    let tg = Some(("telegram", "Telegram"));
    let gm = Some(("gmessages", "Google Messages"));
    for r in [
        room(b, "!wc:beeper.local", "Weekend climbing crew", false, 0, wa, 9),
        room(b, "!fam:beeper.local", "Family", false, 1, wa, 8),
        {
            // A message request, kept apart in the list.
            let mut r = room(b, "!tom:beeper.local", "Tom Okafor", true, 0, wa, 3);
            if let Some(b) = &mut r.bridge {
                b.message_request = true;
            }
            r
        },
        room(b, "!lena:beeper.local", "Lena Koch", true, 0, tg, 7),
        room(b, "!ds:beeper.local", "Design study group", false, 5, tg, 6),
        room(b, "!mum:beeper.local", "Mum", true, 3, gm, 10),
        room(m, "!dana:matrix.org", "Dana Ellis", true, 0, None, 5),
        room(m, "!jonas:matrix.org", "Jonas S.", true, 1, None, 4),
        room(m, "!book:matrix.org", "book-club", false, 2, None, 2),
        room(m, "!flat:matrix.org", "flatmates", false, 0, None, 1),
        room(b, "!tabby-wa:beeper.local", "Tabby", true, 2, wa, 11),
        room(b, "!tabby-tg:beeper.local", "Tabby", true, 1, tg, 12),
    ] {
        inbox.insert_for_demo(r);
    }
    // Beeper's own rooms.
    for (id, name) in [
        ("!notes:beeper.local", "Note to self"),
        ("!reminders:beeper.local", "Reminders"),
        ("!bookmarks:beeper.local", "Bookmarks"),
        ("!updates:beeper.local", "Beeper Updates"),
    ] {
        let mut r = room(b, id, name, false, 0, None, 1);
        r.is_beeper_system = true;
        inbox.insert_for_demo(r);
    }
    // A merged contact (WhatsApp + Telegram).
    let mut tabby = room(b, "!tabby:beeper.local", "Tabby", true, 0, None, 1);
    tabby.merged_members = vec![
        OwnedRoomId::try_from("!tabby-wa:beeper.local").unwrap(),
        OwnedRoomId::try_from("!tabby-tg:beeper.local").unwrap(),
    ];
    inbox.insert_for_demo(tabby);
}
