//! OS notification sinks for [`accord_core::NotificationRouter`].
//!
//! * [`ChannelSink`]: forwards show/dismiss commands over a channel. Used on **Android**, where
//!   the Kotlin side owns `NotificationManagerCompat` (MessagingStyle, RemoteInput reply,
//!   per-account notification channels), and by any UI that wants in-app toasts.
//! * [`FreedesktopSink`] (Linux): `org.freedesktop.Notifications` over D-Bus, with
//!   "Mark as read" / "Reply" actions routed back to the right account.
//!
//! Both report user actions as [`NotificationResponse`]s on a channel; feed those to
//! `AccountManager::handle_notification_response`.

use accord_core::{DisplayNotification, NotificationResponse, NotificationSink, RoomKey};
use tokio::sync::mpsc;

#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod freedesktop;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub use freedesktop::FreedesktopSink;

/// What the platform layer has to do.
#[derive(Debug, Clone, PartialEq)]
pub enum SinkCommand {
    Show(DisplayNotification),
    Dismiss { key: RoomKey, id: u32 },
}

/// Forwards everything to a channel. On Android, a JNI shim drains it and posts notifications;
/// it sends user actions back with [`ChannelSink::responder`].
pub struct ChannelSink {
    tx: mpsc::UnboundedSender<SinkCommand>,
}

impl ChannelSink {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<SinkCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }
}

impl NotificationSink for ChannelSink {
    fn show(&self, n: &DisplayNotification) {
        let _ = self.tx.send(SinkCommand::Show(n.clone()));
    }
    fn dismiss(&self, key: &RoomKey, id: u32) {
        let _ = self.tx.send(SinkCommand::Dismiss { key: key.clone(), id });
    }
}

/// Android notification channel for a notification (created by `dev.accord.AndroidNotifier`):
/// calls ring, mentions and DMs interrupt, everything else is a normal message.
pub fn android_channel_id(n: &DisplayNotification) -> &'static str {
    match n.kind {
        accord_core::NotificationKind::Call => "accord_calls",
        _ if n.is_highlight || n.is_dm => "accord_mentions",
        _ => "accord_messages",
    }
}

/// The notification tag on Android: one notification per room key.
pub fn android_tag(key: &RoomKey) -> String {
    key.to_string()
}

/// What `dev.accord.AndroidNotifier.show` builds a `MessagingStyle` notification from.
pub fn android_payload(n: &DisplayNotification) -> String {
    let lines: Vec<serde_json::Value> = n
        .lines
        .iter()
        .map(|l| {
            serde_json::json!({
                "sender": l.sender_name,
                "body": l.body,
                "ts": l.timestamp_ms,
                "event_id": l.event_id,
            })
        })
        .collect();
    serde_json::json!({
        "tag": android_tag(&n.key),
        "id": platform_id(n),
        "channel": android_channel_id(n),
        "account": n.key.account,
        "room": n.key.room.as_str(),
        "title": n.title,
        "subtitle": n.subtitle(),
        "is_dm": n.is_dm,
        "is_highlight": n.is_highlight,
        "silent": !(n.sound && sounds_enabled()),
        "kind": format!("{:?}", n.kind).to_lowercase(),
        "color": n.account_color & 0xFF_FFFF,
        "lines": lines,
    })
    .to_string()
}

/// A tap, reply, "Mark as read" or swipe-away reported by the Android side, as
/// `{"action": "open"|"reply"|"read"|"dismiss", "account", "room", "text"?}`.
pub fn parse_android_action(json: &str) -> Option<NotificationResponse> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let account: accord_core::AccountId = serde_json::from_value(v.get("account")?.clone()).ok()?;
    let room = accord_core::matrix_sdk::ruma::OwnedRoomId::try_from(v.get("room")?.as_str()?).ok()?;
    let key = RoomKey::new(account, room);
    Some(match v.get("action")?.as_str()? {
        "open" => NotificationResponse::Open(key),
        "read" => NotificationResponse::MarkRead(key),
        "dismiss" => NotificationResponse::Dismissed(key),
        "reply" => {
            let text = v.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            NotificationResponse::Reply { key, text: text.to_owned(), in_reply_to: None }
        }
        _ => return None,
    })
}

/// Stable integer id for an OS notification (Android `notify(id, …)`).
pub fn platform_id(n: &DisplayNotification) -> i32 {
    n.id as i32
}

/// Response channel helper shared by sinks.
pub type ResponseSender = mpsc::UnboundedSender<NotificationResponse>;
pub type ResponseReceiver = mpsc::UnboundedReceiver<NotificationResponse>;

pub fn response_channel() -> (ResponseSender, ResponseReceiver) {
    mpsc::unbounded_channel()
}

/// Drive responses into the manager until the channel closes.
pub async fn pump_responses(manager: std::sync::Arc<accord_core::AccountManager>, mut rx: ResponseReceiver) {
    while let Some(r) = rx.recv().await {
        if let Err(e) = manager.handle_notification_response(r).await {
            tracing::warn!("notification action failed: {e}");
        }
    }
}

static SOUNDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Play a sound with notifications (the app's "Notification sounds" setting).
pub fn set_sounds(on: bool) {
    SOUNDS.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn sounds_enabled() -> bool {
    SOUNDS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use accord_core::{AccountId, NotificationKind, NotificationLine};

    fn sample() -> DisplayNotification {
        DisplayNotification {
            id: 7,
            key: RoomKey::new(AccountId::new(), "!room:example.org".try_into().unwrap()),
            account_label: "Work".into(),
            account_color: 0xFF336699,
            title: "Team".into(),
            room_avatar: None,
            lines: vec![NotificationLine {
                event_id: "$e".into(),
                sender_name: "Alice".into(),
                sender_avatar: None,
                body: "Hi".into(),
                timestamp_ms: 5,
            }],
            kind: NotificationKind::Message,
            is_dm: false,
            is_highlight: true,
            sound: true,
            network: None,
        }
    }

    #[test]
    fn payload_round_trips_the_room_key() {
        let n = sample();
        let v: serde_json::Value = serde_json::from_str(&android_payload(&n)).unwrap();
        assert_eq!(v["channel"], "accord_mentions");
        assert_eq!(v["color"], 0x336699);
        assert_eq!(v["lines"][0]["sender"], "Alice");
        let action = serde_json::json!({"action": "reply", "account": v["account"], "room": v["room"], "text": " ok "});
        assert_eq!(
            parse_android_action(&action.to_string()),
            Some(NotificationResponse::Reply { key: n.key.clone(), text: "ok".into(), in_reply_to: None })
        );
        let open = serde_json::json!({"action": "open", "account": v["account"], "room": v["room"]});
        assert_eq!(parse_android_action(&open.to_string()), Some(NotificationResponse::Open(n.key)));
        assert_eq!(parse_android_action("{}"), None);
        let empty = serde_json::json!({"action": "reply", "account": v["account"], "room": v["room"], "text": ""});
        assert_eq!(parse_android_action(&empty.to_string()), None);
    }
}
