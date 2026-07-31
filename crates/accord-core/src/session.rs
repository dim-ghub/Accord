//! What goes into an account's secret-store entry.

use matrix_sdk::authentication::{matrix::MatrixSession, oauth::OAuthSession};
use matrix_sdk::AuthSession;
use serde::{Deserialize, Serialize};

use accord_store::{AccountId, SecretStore};

use crate::{Error, Result};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "api", content = "session", rename_all = "snake_case")]
pub(crate) enum PersistedSession {
    Matrix(MatrixSession),
    #[serde(rename = "oauth")]
    OAuth(Box<OAuthSession>),
}

impl PersistedSession {
    pub(crate) fn from_auth(s: AuthSession) -> Option<Self> {
        match s {
            AuthSession::Matrix(m) => Some(Self::Matrix(m)),
            AuthSession::OAuth(o) => Some(Self::OAuth(o)),
            _ => None,
        }
    }

    pub(crate) fn into_auth(self) -> AuthSession {
        match self {
            Self::Matrix(m) => AuthSession::Matrix(m),
            Self::OAuth(o) => AuthSession::OAuth(o),
        }
    }
}

/// The single secret blob stored per account.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct AccountSecrets {
    /// `None` while a login is in progress or after a hard logout.
    pub session: Option<PersistedSession>,
    /// Hex-encoded random 256-bit key that encrypts this account's sqlite stores. Used as a
    /// raw key (no KDF): it is already uniformly random and never typed by a human.
    #[serde(alias = "store_passphrase")]
    pub store_key: String,
}

impl AccountSecrets {
    pub(crate) fn fresh() -> Self {
        use rand::RngCore;
        let mut key = [0u8; 32];
        rand::rng().fill_bytes(&mut key);
        Self { session: None, store_key: key.iter().map(|b| format!("{b:02x}")).collect() }
    }

    pub(crate) fn store_key_bytes(&self) -> Vec<u8> {
        (0..self.store_key.len() / 2)
            .filter_map(|i| u8::from_str_radix(&self.store_key[i * 2..i * 2 + 2], 16).ok())
            .collect()
    }

    pub(crate) async fn load(store: &std::sync::Arc<dyn SecretStore>, id: AccountId) -> Result<Option<Self>> {
        let store = store.clone();
        let bytes = tokio::task::spawn_blocking(move || store.get(&id)).await.map_err(Error::other)??;
        bytes.map(|b| serde_json::from_slice(&b).map_err(Error::other)).transpose()
    }

    pub(crate) async fn save(&self, store: &std::sync::Arc<dyn SecretStore>, id: AccountId) -> Result<()> {
        let bytes = serde_json::to_vec(self).map_err(Error::other)?;
        let store = store.clone();
        tokio::task::spawn_blocking(move || store.set(&id, &bytes)).await.map_err(Error::other)??;
        Ok(())
    }

    pub(crate) async fn delete(store: &std::sync::Arc<dyn SecretStore>, id: AccountId) -> Result<()> {
        let store = store.clone();
        tokio::task::spawn_blocking(move || store.delete(&id)).await.map_err(Error::other)??;
        Ok(())
    }
}
