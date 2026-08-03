use std::sync::Arc;

use accord_store::{Paths, SecretStore};

/// How an account syncs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncPreference {
    /// Simplified sliding sync (MSC4186) when the server advertises it, classic `/sync` otherwise.
    #[default]
    Auto,
    /// Always classic `/sync` (useful for servers with broken sliding sync, and for tests).
    ForceClassic,
}

/// How Accord identifies itself to OAuth 2.0 (MAS) authorization servers.
#[derive(Debug, Clone)]
pub struct OAuthClientConfig {
    pub client_name: String,
    pub client_uri: url::Url,
    pub logo_uri: Option<url::Url>,
    pub policy_uri: Option<url::Url>,
    pub tos_uri: Option<url::Url>,
}

impl Default for OAuthClientConfig {
    fn default() -> Self {
        Self {
            client_name: "Accord".into(),
            client_uri: url::Url::parse("https://github.com/dim-ghub/Accord").unwrap(),
            logo_uri: None,
            policy_uri: None,
            tos_uri: None,
        }
    }
}

/// Everything the backend needs from the platform layer.
#[derive(Clone)]
pub struct BackendConfig {
    pub paths: Paths,
    pub secrets: Arc<dyn SecretStore>,
    pub sync: SyncPreference,
    /// Shown in other clients' device lists ("Accord on Linux").
    pub device_display_name: String,
    pub oauth: OAuthClientConfig,
    /// How long a notification is held to coalesce duplicates from accounts sharing a room.
    pub notification_coalesce: std::time::Duration,
    /// Beeper account API and homeserver (overridable for tests / staging).
    pub beeper_api: String,
    pub beeper_homeserver: String,
    /// `appType` sent to Beeper's login API (see `beeper.rs`).
    pub beeper_app_type: String,
}

impl BackendConfig {
    pub fn new(paths: Paths, secrets: Arc<dyn SecretStore>) -> Self {
        let platform = if cfg!(target_os = "android") { "Android" } else { "Linux" };
        Self {
            paths,
            secrets,
            sync: SyncPreference::Auto,
            device_display_name: format!("Accord on {platform}"),
            oauth: OAuthClientConfig::default(),
            notification_coalesce: std::time::Duration::from_millis(800),
            beeper_api: crate::beeper::BEEPER_API.into(),
            beeper_homeserver: crate::beeper::BEEPER_HOMESERVER.into(),
            beeper_app_type: crate::beeper::DEFAULT_APP_TYPE.into(),
        }
    }
}
