//! Account-level settings: the server's account page, sessions (devices), notification
//! keywords and defaults, and ignored users.

use serde::{Deserialize, Serialize};

use crate::{account::Account, rooms::RoomNotificationMode, Error, Result};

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
        use matrix_sdk::ruma::api::client::uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier};
        let id: matrix_sdk::ruma::OwnedDeviceId = id.into();
        match self.client.delete_devices(std::slice::from_ref(&id), None).await {
            Ok(_) => Ok(()),
            Err(e) => {
                let Some(info) = e.as_uiaa_response() else { return Err(e.into()) };
                let Some(password) = password else {
                    return Err(Error::Other("your server wants your password to sign that session out".into()));
                };
                let user = self.client.user_id().ok_or_else(|| Error::Other("not signed in".into()))?;
                let mut auth = Password::new(
                    UserIdentifier::Matrix(MatrixUserIdentifier::new(user.to_string())),
                    password.to_owned(),
                );
                auth.session = info.session.clone();
                self.client.delete_devices(&[id], Some(AuthData::Password(auth))).await?;
                Ok(())
            }
        }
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

    /// People this account ignores.
    pub fn ignored_users(&self) -> Vec<String> {
        self.client.subscribe_to_ignore_user_list_changes().get().iter().map(|u| u.to_string()).collect()
    }
}
