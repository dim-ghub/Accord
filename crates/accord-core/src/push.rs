//! Push when the app is not running (Android: UnifiedPush or FCM).
//!
//! Each account registers its *own* pusher with its own push key (one UnifiedPush instance per
//! account), so the platform layer knows which account a push belongs to. When a push arrives
//! the app wakes the backend and calls [`AccountManager::handle_push`], which fetches and
//! decrypts the event with `matrix_sdk_ui::notification_client::NotificationClient` and feeds
//! it through the same [`crate::NotificationRouter`] as live sync.

use std::sync::Arc;

use matrix_sdk::ruma::{
    api::client::push::{Pusher, PusherIds, PusherInit, PusherKind},
    push::HttpPusherData,
    OwnedEventId, OwnedRoomId,
};
use matrix_sdk_ui::notification_client::{NotificationClient, NotificationProcessSetup, NotificationStatus};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use accord_store::AccountId;

use crate::{account::Account, manager::AccountManager, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushConfig {
    /// Reverse-DNS app id, e.g. `dev.accord.app.android`.
    pub app_id: String,
    /// UnifiedPush endpoint URL or FCM token. Must be unique per account.
    pub pushkey: String,
    /// Matrix push gateway (`…/_matrix/push/v1/notify`). For UnifiedPush this is usually the
    /// distributor's gateway or a public one such as `https://matrix.gateway.unifiedpush.org`.
    pub gateway_url: String,
    pub device_display_name: String,
    pub lang: String,
}

/// The parts of a Matrix push-gateway notification we need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    pub room_id: OwnedRoomId,
    pub event_id: OwnedEventId,
    /// The `pushkey` the gateway delivered to (identifies the account), when present.
    pub pushkey: Option<String>,
}

impl PushPayload {
    /// Accepts the gateway format `{"notification": {"room_id", "event_id", "devices": [...]}}`
    /// as well as a bare `{"room_id", "event_id"}` object.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| Error::Invalid(e.to_string()))?;
        let n = v.get("notification").unwrap_or(&v);
        let room_id =
            n.get("room_id").and_then(|r| r.as_str()).ok_or_else(|| Error::Invalid("push without room_id".into()))?;
        let event_id =
            n.get("event_id").and_then(|r| r.as_str()).ok_or_else(|| Error::Invalid("push without event_id".into()))?;
        let pushkey = n
            .get("devices")
            .and_then(|d| d.as_array())
            .and_then(|d| d.first())
            .and_then(|d| d.get("pushkey"))
            .and_then(|p| p.as_str())
            .map(ToOwned::to_owned);
        Ok(Self {
            room_id: room_id.try_into().map_err(|e: matrix_sdk::IdParseError| Error::Invalid(e.to_string()))?,
            event_id: event_id.try_into().map_err(|e: matrix_sdk::IdParseError| Error::Invalid(e.to_string()))?,
            pushkey,
        })
    }
}

impl Account {
    pub async fn register_pusher(&self, cfg: &PushConfig) -> Result<()> {
        let mut data = HttpPusherData::new(cfg.gateway_url.clone());
        // Event-id-only: the gateway never sees message content; we fetch and decrypt locally.
        data.format = Some(matrix_sdk::ruma::push::PushFormat::EventIdOnly);
        let pusher: Pusher = PusherInit {
            ids: PusherIds::new(cfg.pushkey.clone(), cfg.app_id.clone()),
            kind: PusherKind::Http(data),
            app_display_name: "Accord".into(),
            device_display_name: cfg.device_display_name.clone(),
            profile_tag: None,
            lang: cfg.lang.clone(),
        }
        .into();
        self.client.pusher().set(pusher, false).await?;
        Ok(())
    }

    pub async fn unregister_pusher(&self, app_id: &str, pushkey: &str) -> Result<()> {
        self.client.pusher().delete(PusherIds::new(pushkey.to_owned(), app_id.to_owned())).await?;
        Ok(())
    }

    async fn notification_client(&self) -> Result<NotificationClient> {
        let setup = match self.sync_service().await {
            Some(sync) => NotificationProcessSetup::SingleProcess { sync_service: sync },
            None => NotificationProcessSetup::MultipleProcesses,
        };
        NotificationClient::new(self.client.clone(), setup).await.map_err(Error::other)
    }

    /// Fetch, decrypt and route one pushed event.
    pub async fn handle_push(&self, room_id: &OwnedRoomId, event_id: &OwnedEventId) -> Result<bool> {
        let nc = self.notification_client().await?;
        let item = match nc.get_notification(room_id, event_id).await.map_err(Error::other)? {
            NotificationStatus::Event(item) => item,
            other => {
                debug!(?other, "push resolved to nothing to show");
                return Ok(false);
            }
        };
        let room = match self.client.get_room(room_id) {
            Some(r) => r,
            None => return Ok(false),
        };
        let highlight = item.has_mention.unwrap_or(false)
            || item.actions.as_ref().is_some_and(|a| a.iter().any(|a| a.is_highlight()));
        let sound = item.is_noisy.unwrap_or(false);
        let raw = match &item.raw_event {
            matrix_sdk_ui::notification_client::RawNotificationEvent::Timeline(raw) => {
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent::Sync(raw.clone())
            }
            matrix_sdk_ui::notification_client::RawNotificationEvent::Invite(raw) => {
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent::Stripped(raw.clone().cast())
            }
        };
        let Some(mut n) = self.notification_from_raw(&room, raw, highlight, sound).await else { return Ok(false) };
        n.sender_name = item.sender_display_name.clone().or(n.sender_name);
        n.sender_avatar = item.sender_avatar_url.clone().or(n.sender_avatar);
        n.room_name = item.room_computed_display_name.clone();
        self.shared.router.submit(n);
        Ok(true)
    }
}

/// Public Matrix push gateway for UnifiedPush, used when the push server offers none.
pub const UNIFIEDPUSH_FALLBACK_GATEWAY: &str = "https://matrix.gateway.unifiedpush.org/_matrix/push/v1/notify";

/// Where a UnifiedPush server's own Matrix gateway would be (`<origin>/_matrix/push/v1/notify`).
pub fn unifiedpush_gateway_candidate(endpoint: &str) -> Option<String> {
    let u = url::Url::parse(endpoint).ok()?;
    if !matches!(u.scheme(), "https" | "http") {
        return None;
    }
    let host = u.host_str()?;
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}/_matrix/push/v1/notify", u.scheme()))
}

/// Whether a gateway's discovery answer (`GET …/notify`) says it is a Matrix gateway.
pub fn is_matrix_gateway_answer(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("unifiedpush")?.get("gateway")?.as_str().map(|g| g == "matrix"))
        .unwrap_or(false)
}

/// The Matrix gateway to register a UnifiedPush endpoint with: the push server's own when it
/// has one, else the public UnifiedPush gateway.
pub async fn discover_unifiedpush_gateway(endpoint: &str) -> String {
    if let Some(candidate) = unifiedpush_gateway_candidate(endpoint) {
        let client = crate::tls::http_builder().timeout(std::time::Duration::from_secs(10)).build();
        if let Ok(client) = client {
            if let Ok(res) = client.get(&candidate).send().await {
                if res.status().is_success() {
                    if let Ok(body) = res.bytes().await {
                        if is_matrix_gateway_answer(&body) {
                            return candidate;
                        }
                    }
                }
            }
        }
    }
    UNIFIEDPUSH_FALLBACK_GATEWAY.to_owned()
}

/// Which pusher each account last registered (`push.json` in the data folder), so a restart
/// with the same endpoint doesn't re-register.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRegistrations {
    pub accounts: std::collections::BTreeMap<String, PushConfig>,
}

impl PushRegistrations {
    fn path(data: &std::path::Path) -> std::path::PathBuf {
        data.join("push.json")
    }

    pub fn load(data: &std::path::Path) -> Self {
        std::fs::read(Self::path(data)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, data: &std::path::Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(Error::other)?;
        std::fs::write(Self::path(data), bytes).map_err(Error::other)
    }
}

impl AccountManager {
    /// A UnifiedPush distributor gave `account` a new endpoint: register (or re-register) the
    /// account's Matrix pusher with it, replacing an older endpoint's pusher. Does nothing when
    /// this exact endpoint is already registered.
    pub async fn set_unifiedpush_endpoint(
        &self,
        account: AccountId,
        endpoint: &str,
        app_id: &str,
        device_name: &str,
    ) -> Result<()> {
        let data = self.config().paths.data.clone();
        let mut regs = PushRegistrations::load(&data);
        let key = account.to_string();
        if regs.accounts.get(&key).is_some_and(|c| c.pushkey == endpoint) {
            return Ok(());
        }
        let a = self.account(&account)?;
        if let Some(old) = regs.accounts.get(&key) {
            if let Err(e) = a.unregister_pusher(&old.app_id, &old.pushkey).await {
                warn!(%account, "removing the old pusher failed: {e}");
            }
        }
        let cfg = PushConfig {
            app_id: app_id.to_owned(),
            pushkey: endpoint.to_owned(),
            gateway_url: discover_unifiedpush_gateway(endpoint).await,
            device_display_name: device_name.to_owned(),
            lang: "en".into(),
        };
        a.register_pusher(&cfg).await?;
        regs.accounts.insert(key, cfg);
        regs.save(&data)
    }

    /// The distributor dropped `account`'s endpoint: remove its pusher.
    pub async fn clear_unifiedpush_endpoint(&self, account: AccountId) -> Result<()> {
        let data = self.config().paths.data.clone();
        let mut regs = PushRegistrations::load(&data);
        if let Some(old) = regs.accounts.remove(&account.to_string()) {
            if let Ok(a) = self.account(&account) {
                a.unregister_pusher(&old.app_id, &old.pushkey).await?;
            }
            regs.save(&data)?;
        }
        Ok(())
    }

    /// Entry point for the platform push receiver. `account` is known when the platform maps
    /// push keys to accounts; otherwise every account that knows the room is tried.
    pub async fn handle_push(&self, account: Option<AccountId>, payload: &PushPayload) -> Result<()> {
        let candidates: Vec<Arc<Account>> = match account {
            Some(id) => vec![self.account(&id)?],
            None => self.accounts().into_iter().filter(|a| a.client().get_room(&payload.room_id).is_some()).collect(),
        };
        for a in candidates {
            if let Err(e) = a.handle_push(&payload.room_id, &payload.event_id).await {
                warn!(account = %a.id(), "push handling failed: {e}");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gateway_payload() {
        let p = PushPayload::parse(
            br#"{"notification":{"event_id":"$ev","room_id":"!r:x","counts":{"unread":1},
                "devices":[{"app_id":"dev.accord","pushkey":"https://up.example/abc"}]}}"#,
        )
        .unwrap();
        assert_eq!(p.room_id.as_str(), "!r:x");
        assert_eq!(p.pushkey.as_deref(), Some("https://up.example/abc"));
        assert!(PushPayload::parse(b"{}").is_err());
    }

    #[test]
    fn unifiedpush_gateway_discovery() {
        assert_eq!(
            unifiedpush_gateway_candidate("https://ntfy.example.org/upABC?up=1").as_deref(),
            Some("https://ntfy.example.org/_matrix/push/v1/notify")
        );
        assert_eq!(
            unifiedpush_gateway_candidate("http://10.0.0.2:8080/x").as_deref(),
            Some("http://10.0.0.2:8080/_matrix/push/v1/notify")
        );
        assert_eq!(unifiedpush_gateway_candidate("not a url"), None);
        assert!(is_matrix_gateway_answer(br#"{"unifiedpush":{"gateway":"matrix"}}"#));
        assert!(!is_matrix_gateway_answer(br#"{"unifiedpush":{"gateway":"other"}}"#));
        assert!(!is_matrix_gateway_answer(b"nope"));
    }

    #[test]
    fn registrations_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(PushRegistrations::load(dir.path()), PushRegistrations::default());
        let mut r = PushRegistrations::default();
        r.accounts.insert(
            "a".into(),
            PushConfig {
                app_id: "x".into(),
                pushkey: "https://e".into(),
                gateway_url: UNIFIEDPUSH_FALLBACK_GATEWAY.into(),
                device_display_name: "Phone".into(),
                lang: "en".into(),
            },
        );
        r.save(dir.path()).unwrap();
        assert_eq!(PushRegistrations::load(dir.path()), r);
    }
}
