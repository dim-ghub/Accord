use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use accord_core::{DisplayNotification, NotificationKind, NotificationResponse, NotificationSink, RoomKey};
use notify_rust::{Hint, Notification, NotificationHandle, Timeout, Urgency};
use tracing::{debug, warn};

use crate::ResponseSender;

const ACTION_OPEN: &str = "default";
const ACTION_READ: &str = "mark-read";
const ACTION_REPLY: &str = "inline-reply";

/// freedesktop.org notifications (GNOME, KDE, sway/mako, dunst…).
///
/// * Replaces the room's previous notification (same server-side id).
/// * Actions: click → open, "Mark as read", and "Reply" via the KDE/`inline-reply` hint where
///   the server supports it (others just show the button, which opens the room).
pub struct FreedesktopSink {
    app_name: String,
    responses: ResponseSender,
    /// Server-side notification id per room, so updates replace instead of stacking.
    handles: Arc<Mutex<HashMap<RoomKey, u32>>>,
    inline_reply: bool,
}

impl FreedesktopSink {
    pub fn new(app_name: impl Into<String>, responses: ResponseSender) -> Self {
        // notify-rust's blocking D-Bus calls start their own runtime internally and panic when
        // called from a tokio thread, so make this one from a plain thread.
        let inline_reply = std::thread::scope(|s| {
            s.spawn(|| {
                notify_rust::get_capabilities().map(|caps| caps.iter().any(|c| c == "inline-reply")).unwrap_or(false)
            })
            .join()
            .unwrap_or(false)
        });
        Self { app_name: app_name.into(), responses, handles: Default::default(), inline_reply }
    }

    fn build(&self, n: &DisplayNotification) -> Notification {
        let body = n
            .lines
            .iter()
            .rev()
            .take(4)
            .rev()
            .map(|l| {
                if n.is_dm {
                    escape(&l.body)
                } else {
                    format!("<b>{}</b>: {}", escape(&l.sender_name), escape(&l.body))
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut notif = Notification::new();
        notif
            .appname(&self.app_name)
            .summary(&format!("{} — {}", n.title, n.subtitle()))
            .body(&body)
            .icon("accord")
            .hint(Hint::Category(match n.kind {
                NotificationKind::Call => "call.incoming".into(),
                _ => "im.received".into(),
            }))
            .hint(Hint::DesktopEntry("dev.accord.Accord".into()))
            .urgency(if n.is_highlight || n.kind == NotificationKind::Call {
                Urgency::Critical
            } else {
                Urgency::Normal
            })
            .timeout(Timeout::Default)
            .action(ACTION_OPEN, "Open")
            .action(ACTION_READ, "Mark as read");
        if self.inline_reply {
            notif.action(ACTION_REPLY, "Reply");
        }
        if !n.sound || !crate::sounds_enabled() {
            notif.hint(Hint::SuppressSound(true));
        } else {
            notif.hint(Hint::SoundName("message-new-instant".into()));
        }
        if let Some(id) = self.handles.lock().unwrap().get(&n.key) {
            notif.id(*id);
        }
        notif
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

impl NotificationSink for FreedesktopSink {
    fn show(&self, n: &DisplayNotification) {
        let notif = self.build(n);
        let key = n.key.clone();
        let handles = self.handles.clone();
        let responses = self.responses.clone();
        // `show` and `wait_for_action` block on D-Bus; keep them off the async runtime.
        std::thread::spawn(move || {
            let handle: NotificationHandle = match notif.show() {
                Ok(h) => h,
                Err(e) => {
                    warn!("could not show notification: {e}");
                    return;
                }
            };
            handles.lock().unwrap().insert(key.clone(), handle.id());
            let my_id = handle.id();
            handle.wait_for_action(|action| {
                debug!(action, "notification action");
                let resp = match action {
                    ACTION_OPEN => Some(NotificationResponse::Open(key.clone())),
                    ACTION_READ => Some(NotificationResponse::MarkRead(key.clone())),
                    ACTION_REPLY => Some(NotificationResponse::Open(key.clone())),
                    "__closed" => None,
                    _ => None,
                };
                if let Some(r) = resp {
                    let _ = responses.send(r);
                }
            });
            let mut h = handles.lock().unwrap();
            if h.get(&key) == Some(&my_id) {
                h.remove(&key);
            }
        });
    }

    fn dismiss(&self, key: &RoomKey, _id: u32) {
        let Some(server_id) = self.handles.lock().unwrap().remove(key) else { return };
        // The original handle lives in the thread waiting for actions; close by id over D-Bus.
        let close = async move {
            let conn = zbus::Connection::session().await?;
            conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "CloseNotification",
                &(server_id,),
            )
            .await?;
            Ok::<_, zbus::Error>(())
        };
        let report = |r: Result<(), zbus::Error>| {
            if let Err(e) = r {
                debug!("CloseNotification failed: {e}");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(async move { report(close.await) });
            }
            Err(_) => {
                std::thread::spawn(move || {
                    if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                        report(rt.block_on(close));
                    }
                });
            }
        }
    }
}
