//! Calls and widgets, as far as a client without WebRTC can take them: incoming rings (legacy
//! `m.call.invite` and MatrixRTC ring notifications), whether a room has a call going, declining
//! a legacy call, a link that joins the room's call in Element Call, and the room's widgets.

use matrix_sdk::{
    ruma::{events::StateEventType, RoomId},
    Room,
};
use serde_json::Value;

use crate::{account::Account, manager::BackendEvent, rooms::RoomKey, Error, Result};

/// A room widget (`m.widget` / `im.vector.modular.widgets`), its URL already filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widget {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub url: String,
    /// The URL as the room stores it (`$matrix_…` placeholders), for embedding with the
    /// widget API.
    pub template: String,
}

/// Fill a widget URL template (`$matrix_room_id`, `$matrix_user_id`, …).
pub fn widget_url(template: &str, room: &str, user: &str, display_name: &str, avatar: &str, widget_id: &str) -> String {
    let enc = |s: &str| -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    template
        .replace("$matrix_room_id", &enc(room))
        .replace("$matrix_user_id", &enc(user))
        .replace("$matrix_display_name", &enc(display_name))
        .replace("$matrix_avatar_url", &enc(avatar))
        .replace("$matrix_widget_id", &enc(widget_id))
        .replace("$org.matrix.msc2873.client_theme", "dark")
        .replace("$org.matrix.msc2873.client_language", "en")
}

/// What a raw timeline event means for ringing, if anything: `Some(Ok((video, call_id)))` for a
/// ring, `Some(Err(call_id))` when a legacy call was answered or ended.
type RingSignal = std::result::Result<(bool, Option<String>), String>;

fn ring_signal(v: &Value, now_ms: u64) -> Option<RingSignal> {
    let kind = v["type"].as_str()?;
    let c = &v["content"];
    let ts = v["origin_server_ts"].as_u64().unwrap_or(0);
    match kind {
        "m.call.invite" => {
            // Only ring while the invite is still valid (and not for old history).
            let lifetime = c["lifetime"].as_u64().unwrap_or(60_000);
            if ts + lifetime < now_ms {
                return None;
            }
            let video = c["offer"]["sdp"].as_str().is_some_and(|s| s.contains("m=video"));
            Some(Ok((video, c["call_id"].as_str().map(ToOwned::to_owned))))
        }
        "m.call.answer" | "m.call.hangup" | "m.call.reject" | "m.call.select_answer" => {
            Some(Err(c["call_id"].as_str()?.to_owned()))
        }
        "org.matrix.msc4075.rtc.notification" | "m.rtc.notification" => {
            if ts + 30_000 < now_ms {
                return None;
            }
            let ring = c["notification_type"].as_str() == Some("ring");
            ring.then(|| Ok((c["m.call.intent"].as_str() == Some("video"), None)))
        }
        "org.matrix.msc4075.call.notify" | "m.call.notify" => {
            if ts + 30_000 < now_ms {
                return None;
            }
            (c["notify_type"].as_str() == Some("ring")).then(|| Ok((c["application"].as_str() == Some("m.call"), None)))
        }
        _ => None,
    }
}

impl Account {
    /// Watch for calls in this account's rooms (registered once, with the other handlers).
    pub(crate) fn register_call_handler(self: &std::sync::Arc<Self>) {
        let me = std::sync::Arc::downgrade(self);
        self.client.add_event_handler(
            move |raw: matrix_sdk::ruma::serde::Raw<matrix_sdk::ruma::events::AnySyncMessageLikeEvent>, room: Room| {
                let me = me.clone();
                async move {
                    let Some(me) = me.upgrade() else { return };
                    let Ok(v) = raw.deserialize_as::<Value>() else { return };
                    let own = me.client.user_id().map(|u| u.to_string());
                    let sender = v["sender"].as_str().unwrap_or_default().to_owned();
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or_default();
                    let key = RoomKey::new(me.id, room.room_id().to_owned());
                    match ring_signal(&v, now) {
                        Some(Ok((video, call_id))) if own.as_deref() != Some(sender.as_str()) => {
                            let caller = match room
                                .get_member_no_sync(
                                    &matrix_sdk::ruma::OwnedUserId::try_from(sender.clone()).unwrap_or_else(|_| {
                                        matrix_sdk::ruma::OwnedUserId::try_from("@unknown:invalid").expect("valid")
                                    }),
                                )
                                .await
                            {
                                Ok(Some(m)) => m.name().to_owned(),
                                _ => sender.clone(),
                            };
                            let room_name = room.cached_display_name().map(|n| n.to_string()).unwrap_or_default();
                            let _ = me.shared.events.send(BackendEvent::IncomingCall {
                                room: key,
                                caller,
                                room_name,
                                video,
                                call_id,
                            });
                        }
                        Some(Err(call_id)) => {
                            let _ = me.shared.events.send(BackendEvent::CallEnded { room: key, call_id });
                        }
                        _ => {}
                    }
                }
            },
        );
    }

    /// People in the room's MatrixRTC call (empty when there's none).
    pub fn call_participants(&self, room: &RoomId) -> Vec<String> {
        self.client
            .get_room(room)
            .map(|r| r.active_room_call_participants().into_iter().map(|u| u.to_string()).collect())
            .unwrap_or_default()
    }

    /// Decline a legacy 1:1 call (`m.call.reject`).
    pub async fn decline_call(&self, room: &RoomId, call_id: &str) -> Result<()> {
        let r = self.room(room)?;
        let device = self.client.device_id().map(|d| d.to_string()).unwrap_or_default();
        r.send_raw("m.call.reject", serde_json::json!({ "call_id": call_id, "party_id": device, "version": "1" }))
            .await?;
        Ok(())
    }

    /// A link that opens the room's call in Element Call (in the browser).
    pub fn call_link(&self, room: &RoomId) -> String {
        let r = self.client.get_room(room);
        let name = r.as_ref().and_then(|r| r.cached_display_name()).map(|n| n.to_string()).unwrap_or_default();
        let slug: String =
            name.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
        let server = room.server_name().map(|s| s.to_string()).unwrap_or_default();
        let enc = |s: &str| s.replace('!', "%21").replace(':', "%3A");
        format!(
            "https://call.element.io/room/#/{}?roomId={}&viaServers={}",
            slug.trim_matches('-'),
            enc(room.as_str()),
            server
        )
    }

    /// The room's widgets, with their URLs filled in for this account.
    pub async fn widgets(&self, room: &RoomId) -> Result<Vec<Widget>> {
        let r = self.room(room)?;
        let user = self.client.user_id().map(|u| u.to_string()).unwrap_or_default();
        let (name, avatar) =
            match r.get_member_no_sync(self.client.user_id().ok_or(Error::Other("not signed in".into()))?).await {
                Ok(Some(m)) => (m.name().to_owned(), m.avatar_url().map(|u| u.to_string()).unwrap_or_default()),
                _ => (user.clone(), String::new()),
            };
        let mut out = Vec::new();
        for ty in ["im.vector.modular.widgets", "m.widget"] {
            let Ok(events) = r.get_state_events(StateEventType::from(ty)).await else { continue };
            for ev in events {
                let json = match &ev {
                    matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(raw) => raw.json().get(),
                    matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(raw) => raw.json().get(),
                };
                let Ok(v) = serde_json::from_str::<Value>(json) else { continue };
                let c = &v["content"];
                let Some(template) = c["url"].as_str() else { continue };
                let id = c["id"].as_str().or(v["state_key"].as_str()).unwrap_or_default().to_owned();
                if out.iter().any(|w: &Widget| w.id == id) {
                    continue;
                }
                let kind = c["type"].as_str().unwrap_or("custom").to_owned();
                out.push(Widget {
                    name: c["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&kind).to_owned(),
                    url: widget_url(template, room.as_str(), &user, &name, &avatar, &id),
                    template: template.to_owned(),
                    id,
                    kind,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rings() {
        let now = 1_000_000;
        let invite = json!({"type": "m.call.invite", "origin_server_ts": now - 5_000,
            "content": {"call_id": "c1", "lifetime": 60000, "offer": {"sdp": "v=0\r\nm=audio 9\r\nm=video 9"}}});
        assert_eq!(ring_signal(&invite, now), Some(Ok((true, Some("c1".into())))));
        let old = json!({"type": "m.call.invite", "origin_server_ts": now - 120_000, "content": {"call_id": "c1", "lifetime": 60000}});
        assert_eq!(ring_signal(&old, now), None);
        let hangup = json!({"type": "m.call.hangup", "origin_server_ts": now, "content": {"call_id": "c1"}});
        assert_eq!(ring_signal(&hangup, now), Some(Err("c1".into())));
        let rtc = json!({"type": "org.matrix.msc4075.rtc.notification", "origin_server_ts": now,
            "content": {"notification_type": "ring", "m.call.intent": "audio"}});
        assert_eq!(ring_signal(&rtc, now), Some(Ok((false, None))));
        let notify = json!({"type": "m.call.notify", "origin_server_ts": now, "content": {"notify_type": "notify"}});
        assert_eq!(ring_signal(&notify, now), None);
    }

    #[test]
    fn fills_widget_urls() {
        let u = widget_url(
            "https://w.example/?room=$matrix_room_id&u=$matrix_user_id",
            "!a:b.c",
            "@me:b.c",
            "Me",
            "",
            "w1",
        );
        assert_eq!(u, "https://w.example/?room=%21a%3Ab.c&u=%40me%3Ab.c");
    }
}

/// Element Call, as embedded by Accord (widget mode).
pub const ELEMENT_CALL_URL: &str = "https://call.element.io";

/// A running in-app call: the URL the web view loads and the bridge to the widget driver,
/// which answers Element Call's widget API with this account's session.
pub struct CallSession {
    pub title: String,
    pub url: String,
    pub handle: matrix_sdk::widget::WidgetDriverHandle,
}

/// What a widget asks to be allowed, in words, for the approval prompt.
pub fn describe_capabilities(c: &matrix_sdk::widget::Capabilities) -> Vec<String> {
    use matrix_sdk::widget::Filter;
    let what = |f: &Filter| match f {
        Filter::MessageLike(m) => format!("{m:?}"),
        Filter::State(s) => format!("{s:?}"),
        Filter::ToDevice(t) => format!("{t:?}"),
    };
    let mut out: Vec<String> = Vec::new();
    out.extend(c.read.iter().map(|f| format!("Read {}", what(f))));
    out.extend(c.send.iter().map(|f| format!("Send {}", what(f))));
    if c.requires_client {
        out.push("Run only inside a Matrix client".into());
    }
    if c.download_file {
        out.push("Download files from the room".into());
    }
    if c.send_delayed_event || c.update_delayed_event {
        out.push("Schedule events".into());
    }
    out
}

/// Asks the person before granting a widget what it requests (all or nothing).
type AskFn = std::sync::Arc<
    dyn Fn(String, Vec<String>) -> futures_util::future::BoxFuture<'static, bool> + Send + Sync,
>;

struct AskPerson {
    name: String,
    ask: AskFn,
}

impl matrix_sdk::widget::CapabilitiesProvider for AskPerson {
    async fn acquire_capabilities(&self, capabilities: matrix_sdk::widget::Capabilities) -> matrix_sdk::widget::Capabilities {
        let list = describe_capabilities(&capabilities);
        if list.is_empty() || (self.ask)(self.name.clone(), list).await {
            capabilities
        } else {
            matrix_sdk::widget::Capabilities::default()
        }
    }
}

/// Element Call is ours to embed: grant it the capabilities it asks for.
struct TrustedCall;

impl matrix_sdk::widget::CapabilitiesProvider for TrustedCall {
    async fn acquire_capabilities(&self, capabilities: matrix_sdk::widget::Capabilities) -> matrix_sdk::widget::Capabilities {
        capabilities
    }
}

impl Account {
    /// Start (or join) the room's call in an embedded Element Call: returns the URL to load in a
    /// web view and the handle its postMessage traffic goes through. The widget driver runs
    /// until the web view disconnects (the handle is dropped).
    pub async fn start_element_call(&self, room: &RoomId, video: bool) -> Result<CallSession> {
        use matrix_sdk::widget::{
            ClientProperties, EncryptionSystem, Intent, VirtualElementCallWidgetConfig,
            VirtualElementCallWidgetProperties, WidgetDriver, WidgetSettings,
        };
        let r = self.room(room)?;
        let joining = !self.call_participants(room).is_empty();
        let dm = r.is_direct().await.unwrap_or(false);
        let intent = match (joining, dm) {
            (true, true) => Intent::JoinExistingDm,
            (true, false) => Intent::JoinExisting,
            (false, true) => Intent::StartCallDm,
            (false, false) => Intent::StartCall,
        };
        let encrypted = r.latest_encryption_state().await.map(|s| s.is_encrypted()).unwrap_or(false);
        let props = VirtualElementCallWidgetProperties {
            element_call_url: ELEMENT_CALL_URL.to_owned(),
            widget_id: uuid::Uuid::new_v4().to_string(),
            // The web view is top level: Element Call talks to itself, and the bridge listens.
            parent_url: Some(ELEMENT_CALL_URL.to_owned()),
            encryption: if encrypted { EncryptionSystem::PerParticipantKeys } else { EncryptionSystem::Unencrypted },
            ..Default::default()
        };
        let config = VirtualElementCallWidgetConfig {
            intent: Some(intent),
            controlled_audio_devices: Some(false),
            ..Default::default()
        };
        let _ = video; // Element Call asks for the camera in its lobby.
        let settings = WidgetSettings::new_virtual_element_call_widget(props, config).map_err(Error::other)?;
        let url = settings
            .generate_webview_url(&r, ClientProperties::new("dev.accord.Accord", None, Some("dark".into())))
            .await
            .map_err(Error::other)?;
        let title = r.cached_display_name().map(|n| n.to_string()).unwrap_or_else(|| "Accord Call".into());
        let (driver, handle) = WidgetDriver::new(settings);
        tokio::spawn(async move {
            let _ = driver.run(r, TrustedCall).await;
        });
        Ok(CallSession { title, url: url.to_string(), handle })
    }
}

impl Account {
    /// Embed a room widget with the widget API: the URL to load and the driver handle. What
    /// the widget asks for is put to the person through `ask` (widget name, capabilities)
    /// first; refused, it runs with no access to the room.
    pub async fn open_widget(&self, room: &RoomId, widget: &Widget, ask: AskFn) -> Result<CallSession> {
        use matrix_sdk::widget::{ClientProperties, WidgetDriver, WidgetSettings};
        let r = self.room(room)?;
        let settings = WidgetSettings::new(widget.id.clone(), true, &widget.template).map_err(Error::other)?;
        let url = settings
            .generate_webview_url(&r, ClientProperties::new("dev.accord.Accord", None, Some("dark".into())))
            .await
            .map_err(Error::other)?;
        let title = widget.name.clone();
        let (driver, handle) = WidgetDriver::new(settings);
        let provider = AskPerson { name: widget.name.clone(), ask };
        tokio::spawn(async move {
            let _ = driver.run(r, provider).await;
        });
        Ok(CallSession { title, url: url.to_string(), handle })
    }
}
