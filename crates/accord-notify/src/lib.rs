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

/// Android notification channel id for an account: one channel per account lets the user tune
/// sound/importance per account in system settings.
pub fn android_channel_id(n: &DisplayNotification) -> String {
    let kind = if n.is_highlight || n.is_dm { "important" } else { "messages" };
    format!("accord.{}.{}", n.key.account, kind)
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
