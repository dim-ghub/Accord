//! Account-level settings: the server's account page, sessions (devices), notification
//! keywords and defaults, and ignored users.

use serde::{Deserialize, Serialize};

use crate::{account::Account, rooms::RoomNotificationMode, Error, Result};

/// 90 days in milliseconds: threshold for marking a session inactive.
pub const INACTIVE_SESSION_MS: u64 = 90 * 24 * 60 * 60 * 1000;

/// One signed-in session of this account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: Option<String>,
    pub last_seen_ip: Option<String>,
    pub last_seen_ms: Option<u64>,
    /// This is the session Accord is using.
    pub current: bool,
}

impl DeviceInfo {
    /// Whether this session has been inactive for more than 90 days (never true for the current session).
    pub fn is_inactive(&self, now_ms: u64) -> bool {
        if self.current {
            return false;
        }
        match self.last_seen_ms {
            Some(ts) => now_ms.saturating_sub(ts) > INACTIVE_SESSION_MS,
            None => true,
        }
    }

    /// Best-effort client category inferred from the session's display name / user-agent.
    pub fn client_kind(&self) -> &'static str {
        let lower = self.name.as_deref().unwrap_or_default().to_ascii_lowercase();
        if lower.contains("android") || lower.contains("ios") || lower.contains("iphone") || lower.contains("mobile") {
            "Mobile"
        } else if lower.contains("firefox")
            || lower.contains("chrome")
            || lower.contains("safari")
            || lower.contains("edge")
            || lower.contains("web")
            || lower.contains("http")
        {
            "Web"
        } else if lower.contains("linux")
            || lower.contains("macos")
            || lower.contains("windows")
            || lower.contains("desktop")
            || lower.contains("accord")
        {
            "Desktop"
        } else {
            "Device"
        }
    }

    /// Material symbol name for this session's client type.
    pub fn client_icon(&self) -> &'static str {
        if self.current {
            return "computer";
        }
        match self.client_kind() {
            "Mobile" => "smartphone",
            "Web" => "language",
            "Desktop" => "computer",
            _ => "devices",
        }
    }
}

impl Account {
    /// The server's account management page (password, email, sessions, deactivation), for
    /// accounts signed in through the browser (OAuth / MAS).
    pub async fn account_management_url(&self) -> Option<String> {
        let meta = self.client.oauth().cached_server_metadata().await.ok()?;
        meta.account_management_uri.map(|u| u.to_string())
    }

    pub async fn devices(&self) -> Result<Vec<DeviceInfo>> {
        let me = self.client.device_id().map(|d| d.to_string());
        let res = self.client.devices().await?;
        let mut out: Vec<DeviceInfo> = res
            .devices
            .into_iter()
            .map(|d| DeviceInfo {
                current: me.as_deref() == Some(d.device_id.as_str()),
                id: d.device_id.to_string(),
                name: d.display_name,
                last_seen_ip: d.last_seen_ip,
                last_seen_ms: d.last_seen_ts.map(|t| u64::from(t.0)),
            })
            .collect();
        out.sort_by(|a, b| b.current.cmp(&a.current).then(b.last_seen_ms.cmp(&a.last_seen_ms)));
        Ok(out)
    }

    pub async fn rename_device(&self, id: &str, name: &str) -> Result<()> {
        let id: matrix_sdk::ruma::OwnedDeviceId = id.into();
        self.client.rename_device(&id, name).await?;
        Ok(())
    }

    /// Sign out another session. Servers ask for the password again; accounts signed in through
    /// the browser manage sessions on the account page instead.
    pub async fn delete_device(&self, id: &str, password: Option<&str>) -> Result<()> {
        self.delete_devices(&[id.to_owned()], password).await
    }

    /// Sign out multiple sessions in a single `/delete_devices` call (with optional UIAA password).
    pub async fn delete_devices(&self, ids: &[String], password: Option<&str>) -> Result<()> {
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier};
        if ids.is_empty() {
            return Ok(());
        }
        let owned: Vec<matrix_sdk::ruma::OwnedDeviceId> = ids.iter().map(|s| s.as_str().into()).collect();
        match self.client.delete_devices(&owned, None).await {
            Ok(_) => Ok(()),
            Err(e) => {
                let Some(info) = e.as_uiaa_response() else { return Err(e.into()) };
                let Some(password) = password else {
                    return Err(Error::Other("your server wants your password to sign those sessions out".into()));
                };
                let user = self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?;
                let mut auth = Password::new(
                    UserIdentifier::Matrix(MatrixUserIdentifier::new(user.to_string())),
                    password.to_owned(),
                );
                auth.session = info.session.clone();
                self.client.delete_devices(&owned, Some(AuthData::Password(auth))).await?;
                Ok(())
            }
        }
    }

    /// Password authentication for a server's second ask (user-interactive auth).
    fn password_auth(
        &self,
        session: Option<String>,
        password: &str,
    ) -> Result<matrix_sdk::ruma::api::client::uiaa::AuthData> {
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier};
        let user = self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?;
        let mut auth =
            Password::new(UserIdentifier::Matrix(MatrixUserIdentifier::new(user.to_string())), password.to_owned());
        auth.session = session;
        Ok(AuthData::Password(auth))
    }

    /// Change the account password (servers without an account page). `current` answers the
    /// server's request to confirm it's you.
    pub async fn change_password(&self, current: &str, new: &str) -> Result<()> {
        let account = self.client.account();
        match account.change_password(new, None).await {
            Ok(_) => Ok(()),
            Err(e) => {
                let Some(info) = e.as_uiaa_response() else { return Err(e.into()) };
                let auth = self.password_auth(info.session.clone(), current)?;
                account.change_password(new, Some(auth)).await?;
                Ok(())
            }
        }
    }

    /// Close the account for good. `erase` also asks the server to forget your messages.
    pub async fn deactivate(&self, password: &str, erase: bool) -> Result<()> {
        let account = self.client.account();
        match account.deactivate(None, None, erase).await {
            Ok(_) => Ok(()),
            Err(e) => {
                let Some(info) = e.as_uiaa_response() else { return Err(e.into()) };
                let auth = self.password_auth(info.session.clone(), password)?;
                account.deactivate(None, Some(auth), erase).await?;
                Ok(())
            }
        }
    }

    /// Start over with encryption: new cross-signing identity, new backup and a new recovery key
    /// (returned). Old encrypted history you have no keys for stays unreadable. Browser-signed-in
    /// accounts approve it on a page (`approve` gets the address, and the call waits up to two
    /// minutes); others confirm with `password`.
    pub async fn reset_identity(&self, password: Option<&str>, approve: impl FnOnce(String)) -> Result<String> {
        use matrix_sdk::encryption::CrossSigningResetAuthType;
        let recovery = self.client.encryption().recovery();
        if let Some(handle) = recovery.reset_identity().await? {
            match handle.auth_type() {
                CrossSigningResetAuthType::Uiaa(uiaa) => {
                    let Some(password) = password.filter(|p| !p.is_empty()) else {
                        handle.cancel().await;
                        return Err(Error::Other("your server wants your password to reset encryption".into()));
                    };
                    let auth = self.password_auth(Some(uiaa.session().to_owned()), password)?;
                    handle.reset(auth).await?;
                }
                CrossSigningResetAuthType::OAuth(oauth) => {
                    approve(oauth.approval_url.to_string());
                    handle.reset(oauth.as_auth_data()).await?;
                }
            }
        }
        Ok(recovery.enable().await?)
    }

    /// Words that notify you wherever they are said.
    pub async fn keywords(&self) -> Vec<String> {
        self.client.notification_settings().await.enabled_keywords().await.into_iter().collect()
    }

    pub async fn add_keyword(&self, word: &str) -> Result<()> {
        self.client
            .notification_settings()
            .await
            .add_keyword(word.trim().to_owned())
            .await
            .map_err(|e| Error::Other(e.to_string()))
    }

    pub async fn remove_keyword(&self, word: &str) -> Result<()> {
        self.client.notification_settings().await.remove_keyword(word).await.map_err(|e| Error::Other(e.to_string()))
    }

    /// The default notification level for DMs (`one_to_one`) or group rooms.
    pub async fn default_notification_mode(&self, one_to_one: bool) -> RoomNotificationMode {
        use matrix_sdk::notification_settings::{IsEncrypted, IsOneToOne};
        self.client
            .notification_settings()
            .await
            .get_default_room_notification_mode(IsEncrypted::Yes, IsOneToOne::from(one_to_one))
            .await
            .into()
    }

    pub async fn set_default_notification_mode(&self, one_to_one: bool, mode: RoomNotificationMode) -> Result<()> {
        use matrix_sdk::notification_settings::{IsEncrypted, IsOneToOne, RoomNotificationMode as M};
        let m = match mode {
            RoomNotificationMode::AllMessages => M::AllMessages,
            RoomNotificationMode::MentionsAndKeywordsOnly => M::MentionsAndKeywordsOnly,
            RoomNotificationMode::Mute => M::Mute,
        };
        let settings = self.client.notification_settings().await;
        for enc in [IsEncrypted::Yes, IsEncrypted::No] {
            settings
                .set_default_room_notification_mode(enc, IsOneToOne::from(one_to_one), m)
                .await
                .map_err(|e| Error::Other(e.to_string()))?;
        }
        Ok(())
    }

    /// Snapshot of all standard Matrix push rule categories for Settings -> Notifications.
    pub async fn push_rules(&self) -> PushRuleSnapshot {
        use matrix_sdk::{
            notification_settings::{IsEncrypted, IsOneToOne},
            ruma::push::{PredefinedOverrideRuleId, PredefinedUnderrideRuleId, RuleKind},
        };
        let s = self.client.notification_settings().await;
        let is_on = |kind: RuleKind, id: &str, default: bool| {
            let s = s.clone();
            let id = id.to_owned();
            async move { s.is_push_rule_enabled(kind, &id).await.unwrap_or(default) }
        };
        PushRuleSnapshot {
            dm_unencrypted: s.get_default_room_notification_mode(IsEncrypted::No, IsOneToOne::Yes).await.into(),
            dm_encrypted: s.get_default_room_notification_mode(IsEncrypted::Yes, IsOneToOne::Yes).await.into(),
            group_unencrypted: s.get_default_room_notification_mode(IsEncrypted::No, IsOneToOne::No).await.into(),
            group_encrypted: s.get_default_room_notification_mode(IsEncrypted::Yes, IsOneToOne::No).await.into(),
            room_mentions: is_on(RuleKind::Override, PredefinedOverrideRuleId::IsRoomMention.as_str(), true).await,
            invites: is_on(RuleKind::Override, PredefinedOverrideRuleId::InviteForMe.as_str(), true).await,
            calls: is_on(RuleKind::Underride, PredefinedUnderrideRuleId::Call.as_str(), true).await,
            room_upgrades: is_on(RuleKind::Override, PredefinedOverrideRuleId::Tombstone.as_str(), false).await,
            suppress_bots: is_on(RuleKind::Override, PredefinedOverrideRuleId::SuppressNotices.as_str(), true).await,
        }
    }

    /// Set the default notification mode for a specific room category (encrypted vs unencrypted, DM vs group).
    pub async fn set_room_push_default(
        &self,
        encrypted: bool,
        one_to_one: bool,
        mode: RoomNotificationMode,
    ) -> Result<()> {
        use matrix_sdk::notification_settings::{IsEncrypted, IsOneToOne, RoomNotificationMode as M};
        let m = match mode {
            RoomNotificationMode::AllMessages => M::AllMessages,
            RoomNotificationMode::MentionsAndKeywordsOnly => M::MentionsAndKeywordsOnly,
            RoomNotificationMode::Mute => M::Mute,
        };
        self.client
            .notification_settings()
            .await
            .set_default_room_notification_mode(IsEncrypted::from(encrypted), IsOneToOne::from(one_to_one), m)
            .await
            .map_err(|e| Error::Other(e.to_string()))
    }

    /// Enable or disable a standard Matrix push rule toggle.
    pub async fn set_push_rule_toggle(&self, toggle: PushRuleToggle, enabled: bool) -> Result<()> {
        use matrix_sdk::ruma::push::{PredefinedOverrideRuleId, PredefinedUnderrideRuleId, RuleKind};
        let (kind, id) = match toggle {
            PushRuleToggle::RoomMentions => (RuleKind::Override, PredefinedOverrideRuleId::IsRoomMention.as_str()),
            PushRuleToggle::Invites => (RuleKind::Override, PredefinedOverrideRuleId::InviteForMe.as_str()),
            PushRuleToggle::Calls => (RuleKind::Underride, PredefinedUnderrideRuleId::Call.as_str()),
            PushRuleToggle::RoomUpgrades => (RuleKind::Override, PredefinedOverrideRuleId::Tombstone.as_str()),
            PushRuleToggle::SuppressBots => (RuleKind::Override, PredefinedOverrideRuleId::SuppressNotices.as_str()),
        };
        self.client
            .notification_settings()
            .await
            .set_push_rule_enabled(kind, id, enabled)
            .await
            .map_err(|e| Error::Other(e.to_string()))
    }

    /// People this account ignores.
    pub fn ignored_users(&self) -> Vec<String> {
        self.client.subscribe_to_ignore_user_list_changes().get().iter().map(|u| u.to_string()).collect()
    }

    /// Whether invites from people who don't share a room with you should be ignored.
    pub async fn ignore_unknown_invites(&self) -> bool {
        use matrix_sdk::ruma::events::GlobalAccountDataEventType;
        let Ok(Some(raw)) = self
            .client
            .account()
            .account_data_raw(GlobalAccountDataEventType::from("dev.accord.invite_rules"))
            .await
        else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(raw.json().get())
            .ok()
            .and_then(|v| v["content"]["ignore_unknown"].as_bool())
            .unwrap_or(false)
    }

    /// Persist the "ignore invites from unknown people" rule in Matrix account data.
    pub async fn set_ignore_unknown_invites(&self, ignore: bool) -> Result<()> {
        use matrix_sdk::ruma::events::GlobalAccountDataEventType;
        let content = serde_json::json!({ "ignore_unknown": ignore });
        let raw = matrix_sdk::ruma::serde::Raw::new(&content).map_err(Error::other)?.cast_unchecked();
        self.client
            .account()
            .set_account_data_raw(GlobalAccountDataEventType::from("dev.accord.invite_rules"), raw)
            .await?;
        Ok(())
    }

    /// Subscribed Mjolnir / Draupnir moderation policy lists (`org.matrix.mjolnir.watched_lists`).
    pub async fn moderation_policy_lists(&self) -> Vec<ModerationPolicyList> {
        use matrix_sdk::ruma::events::{GlobalAccountDataEventType, StateEventType};
        let refs = match self
            .client
            .account()
            .account_data_raw(GlobalAccountDataEventType::from("org.matrix.mjolnir.watched_lists"))
            .await
        {
            Ok(Some(raw)) => serde_json::from_str::<serde_json::Value>(raw.json().get())
                .ok()
                .and_then(|v| {
                    v["content"]["references"].as_array().map(|arr| {
                        arr.iter().filter_map(|x| x.as_str().map(ToOwned::to_owned)).collect::<Vec<_>>()
                    })
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut out = Vec::with_capacity(refs.len());
        for room_id_str in refs {
            let mut name = room_id_str.clone();
            let mut rule_count = 0usize;
            if let Ok(rid) = matrix_sdk::ruma::RoomId::parse(&room_id_str) {
                if let Some(r) = self.client.get_room(&rid) {
                    if let Some(dn) = r.cached_display_name() {
                        name = dn.to_string();
                    }
                    for ty in ["m.policy.rule.user", "m.policy.rule.room", "m.policy.rule.server"] {
                        if let Ok(evs) = r.get_state_events(StateEventType::from(ty)).await {
                            rule_count += evs.len();
                        }
                    }
                }
            }
            out.push(ModerationPolicyList { room_id: room_id_str, name, rule_count });
        }
        out
    }

    /// Subscribe to a Mjolnir / Draupnir moderation policy list room (by room ID or `#alias:server`).
    pub async fn subscribe_policy_list(&self, room_or_alias: &str) -> Result<ModerationPolicyList> {
        use matrix_sdk::ruma::events::GlobalAccountDataEventType;
        let input = room_or_alias.trim();
        if input.is_empty() {
            return Err(Error::Other("Enter a room ID or alias".into()));
        }
        let room_id = if input.starts_with('#') {
            let alias = matrix_sdk::ruma::RoomAliasId::parse(input)
                .map_err(|e| Error::Other(format!("Invalid room alias: {e}")))?;
            self.client.resolve_room_alias(&alias).await?.room_id
        } else {
            matrix_sdk::ruma::RoomId::parse(input)
                .map_err(|e| Error::Other(format!("Invalid room ID: {e}")))?
        };
        if self.client.get_room(&room_id).is_none() {
            let _ = self.client.join_room_by_id(&room_id).await;
        }
        let mut lists = self.moderation_policy_lists().await;
        let rid_str = room_id.to_string();
        if !lists.iter().any(|l| l.room_id == rid_str) {
            let mut refs: Vec<String> = lists.iter().map(|l| l.room_id.clone()).collect();
            refs.push(rid_str.clone());
            let content = serde_json::json!({ "references": refs });
            let raw = matrix_sdk::ruma::serde::Raw::new(&content).map_err(Error::other)?.cast_unchecked();
            self.client
                .account()
                .set_account_data_raw(GlobalAccountDataEventType::from("org.matrix.mjolnir.watched_lists"), raw)
                .await?;
            lists = self.moderation_policy_lists().await;
        }
        Ok(lists
            .into_iter()
            .find(|l| l.room_id == rid_str)
            .unwrap_or(ModerationPolicyList { room_id: rid_str.clone(), name: rid_str, rule_count: 0 }))
    }

    /// Unsubscribe from a Mjolnir / Draupnir moderation policy list room.
    pub async fn unsubscribe_policy_list(&self, room_id: &str) -> Result<()> {
        use matrix_sdk::ruma::events::GlobalAccountDataEventType;
        let refs: Vec<String> = self
            .moderation_policy_lists()
            .await
            .into_iter()
            .filter(|l| l.room_id != room_id)
            .map(|l| l.room_id)
            .collect();
        let content = serde_json::json!({ "references": refs });
        let raw = matrix_sdk::ruma::serde::Raw::new(&content).map_err(Error::other)?.cast_unchecked();
        self.client
            .account()
            .set_account_data_raw(GlobalAccountDataEventType::from("org.matrix.mjolnir.watched_lists"), raw)
            .await?;
        Ok(())
    }
}

/// Granular Matrix push rule toggles for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRuleSnapshot {
    pub dm_unencrypted: RoomNotificationMode,
    pub dm_encrypted: RoomNotificationMode,
    pub group_unencrypted: RoomNotificationMode,
    pub group_encrypted: RoomNotificationMode,
    pub room_mentions: bool,
    pub invites: bool,
    pub calls: bool,
    pub room_upgrades: bool,
    pub suppress_bots: bool,
}

impl Default for PushRuleSnapshot {
    fn default() -> Self {
        Self {
            dm_unencrypted: RoomNotificationMode::AllMessages,
            dm_encrypted: RoomNotificationMode::AllMessages,
            group_unencrypted: RoomNotificationMode::AllMessages,
            group_encrypted: RoomNotificationMode::AllMessages,
            room_mentions: true,
            invites: true,
            calls: true,
            room_upgrades: false,
            suppress_bots: true,
        }
    }
}

/// Standard Matrix push rule switches exposed in Settings -> Notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushRuleToggle {
    RoomMentions,
    Invites,
    Calls,
    RoomUpgrades,
    SuppressBots,
}

/// A subscribed Mjolnir / Draupnir moderation policy list room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationPolicyList {
    pub room_id: String,
    pub name: String,
    pub rule_count: usize,
}

/// Matrix policy rule glob matching (`*` = zero or more chars, `?` = single char, per MSC2313).
pub fn policy_matches_glob(pattern: &str, value: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    let (mut pi, mut vi) = (0usize, 0usize);
    let (mut star_p, mut star_v) = (None, 0usize);
    while vi < v.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == v[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_v = vi;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_v += 1;
            vi = star_v;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A status message as it is stored: trimmed, single line, at most 128 characters; empty
/// means none.
pub fn normalize_status(status: Option<&str>) -> Option<String> {
    let s = status?.split_whitespace().collect::<Vec<_>>().join(" ");
    let s: String = s.chars().take(128).collect();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod status_tests {
    use super::normalize_status;

    #[test]
    fn normalizes() {
        assert_eq!(normalize_status(None), None);
        assert_eq!(normalize_status(Some("   ")), None);
        assert_eq!(normalize_status(Some(" On  a\nbreak ")), Some("On a break".into()));
        assert_eq!(normalize_status(Some(&"x".repeat(200))).map(|s| s.len()), Some(128));
    }

    #[test]
    fn policy_glob_matching() {
        use super::policy_matches_glob;
        assert!(policy_matches_glob("*@spam.example", "@bot@spam.example"));
        assert!(policy_matches_glob("@bad_?:example.org", "@bad_1:example.org"));
        assert!(!policy_matches_glob("@bad_?:example.org", "@bad_12:example.org"));
        assert!(policy_matches_glob("*:evil.tld", "@alice:evil.tld"));
        assert!(!policy_matches_glob("*:evil.tld", "@alice:good.tld"));
    }

    #[test]
    fn device_inactivity_and_client_kind() {
        use super::{DeviceInfo, INACTIVE_SESSION_MS};
        let now = 200 * 24 * 60 * 60 * 1000u64;
        let active = DeviceInfo {
            id: "A".into(),
            name: Some("Element Android".into()),
            last_seen_ip: Some("1.2.3.4".into()),
            last_seen_ms: Some(now - 10_000),
            current: false,
        };
        assert!(!active.is_inactive(now));
        assert_eq!(active.client_kind(), "Mobile");
        assert_eq!(active.client_icon(), "smartphone");

        let stale = DeviceInfo {
            id: "B".into(),
            name: Some("Firefox on Linux".into()),
            last_seen_ip: None,
            last_seen_ms: Some(now - INACTIVE_SESSION_MS - 1),
            current: false,
        };
        assert!(stale.is_inactive(now));
        assert_eq!(stale.client_kind(), "Web");
    }
}

/// Someone's online status, as their server reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceInfo {
    pub online: bool,
    /// Away / idle.
    pub away: bool,
    pub last_active_ms_ago: Option<u64>,
    pub status: Option<String>,
}

impl Account {
    /// The other person's status in a direct chat. `None` when the room isn't a DM, the server
    /// doesn't share presence (Beeper and matrix.org don't), or nothing is known.
    pub async fn dm_presence(&self, room: &matrix_sdk::ruma::RoomId) -> Option<PresenceInfo> {
        let r = self.client.get_room(room)?;
        let targets = r.direct_targets();
        let user = targets.iter().find_map(|t| t.as_user_id())?.to_owned();
        self.user_presence(user.as_str()).await
    }

    /// Anyone's online status and custom status message (`status_msg`), when their server
    /// shares presence. `None` when nothing is known.
    pub async fn user_presence(&self, user: &str) -> Option<PresenceInfo> {
        use matrix_sdk::ruma::{api::client::presence::get_presence, presence::PresenceState};
        if self.is_beeper() {
            return None; // Beeper answers 501: it has no presence.
        }
        let user = matrix_sdk::ruma::UserId::parse(user).ok()?;
        let res = self.client.send(get_presence::v3::Request::new(user)).await.ok()?;
        #[allow(deprecated)]
        let status = res.status_msg.filter(|s| !s.is_empty());
        let last = res.last_active_ago.map(|d| d.as_millis() as u64);
        // Servers without presence answer "offline" with nothing else; treat that as unknown.
        if res.presence == PresenceState::Offline && last.is_none() && status.is_none() {
            return None;
        }
        Some(PresenceInfo {
            online: res.presence == PresenceState::Online || res.currently_active == Some(true),
            away: res.presence == PresenceState::Unavailable,
            last_active_ms_ago: last,
            status,
        })
    }

    /// Your own custom status message, if one is set.
    pub async fn own_status_message(&self) -> Option<String> {
        let me = self.client.user_id()?.to_string();
        self.user_presence(&me).await.and_then(|p| p.status)
    }

    /// Set (or with `None` / empty, clear) your custom status message. `share_online` keeps
    /// your presence as online; otherwise it stays offline and only the message is shared.
    pub async fn set_status_message(&self, status: Option<&str>, share_online: bool) -> Result<()> {
        use matrix_sdk::ruma::{api::client::presence::set_presence, presence::PresenceState};
        if self.is_beeper() {
            return Err(Error::Other("This server doesn't support status messages".into()));
        }
        let user = self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?.to_owned();
        let state = if share_online { PresenceState::Online } else { PresenceState::Offline };
        let mut req = set_presence::v3::Request::new(user, state);
        req.status_msg = Some(normalize_status(status).unwrap_or_default());
        self.client.send(req).await?;
        Ok(())
    }

    /// Share (or stop sharing) that you're online.
    pub async fn set_presence(&self, share: bool) -> Result<()> {
        use matrix_sdk::ruma::{api::client::presence::set_presence, presence::PresenceState};
        let user = self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?.to_owned();
        let state = if share { PresenceState::Online } else { PresenceState::Offline };
        if self.is_beeper() {
            return Ok(()); // Beeper has no presence.
        }
        self.client.send(set_presence::v3::Request::new(user, state)).await?;
        Ok(())
    }
}
