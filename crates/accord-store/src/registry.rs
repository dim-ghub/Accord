use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::{atomic_write, Paths, Result, StoreError};

/// Local, stable account id. Deliberately *not* the MXID: logging in again as the same user
/// gets a fresh id (and fresh stores), and the id never leaks into Matrix traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountId(uuid::Uuid);

impl AccountId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for AccountId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.simple())
    }
}

impl FromStr for AccountId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        uuid::Uuid::parse_str(s).map(Self)
    }
}

/// What kind of homeserver this account lives on. Enables provider-specific behaviour
/// (Beeper login, `com.beeper.*` extensions) without affecting other accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    #[default]
    Generic,
    Beeper,
}

/// Accord-level notification override, applied on top of the account's server push rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NotificationOverride {
    /// Follow the account's push rules.
    #[default]
    Default,
    /// Only mentions, keywords and DMs flagged as highlights.
    MentionsOnly,
    /// Never show OS notifications for this account (unread counts still update).
    Off,
}

/// Non-secret description of an account. Secrets live in a [`crate::SecretStore`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountMeta {
    pub id: AccountId,
    /// Full MXID, e.g. `@me:beeper.com`.
    pub user_id: String,
    /// Resolved client-server API base URL.
    pub homeserver: String,
    #[serde(default)]
    pub kind: AccountKind,
    /// User-chosen label shown in the UI ("Beeper", "matrix.org").
    pub label: String,
    /// ARGB accent colour used to tag this account's rooms and notifications.
    pub color: u32,
    /// Position in the account rail.
    pub order: u32,
    /// Disabled accounts keep their data but do not sync or notify.
    pub enabled: bool,
    #[serde(default)]
    pub notifications: NotificationOverride,
    /// Seconds since the Unix epoch.
    pub created_at: u64,
}

impl AccountMeta {
    pub fn new(user_id: impl Into<String>, homeserver: impl Into<String>, kind: AccountKind) -> Self {
        let user_id = user_id.into();
        let label = match kind {
            AccountKind::Beeper => "Beeper".to_owned(),
            AccountKind::Generic => user_id.split_once(':').map(|(_, s)| s).unwrap_or(&user_id).to_owned(),
        };
        Self {
            id: AccountId::new(),
            homeserver: homeserver.into(),
            user_id,
            kind,
            label,
            color: match kind {
                AccountKind::Beeper => 0xFF7B61FF,
                AccountKind::Generic => 0xFF0DBD8B,
            },
            order: 0,
            enabled: true,
            notifications: NotificationOverride::Default,
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryFile {
    version: u32,
    accounts: Vec<AccountMeta>,
}

/// The `accounts.json` registry. Cheap to clone the data out of; every mutation is persisted
/// immediately and atomically.
#[derive(Debug)]
pub struct AccountRegistry {
    path: std::path::PathBuf,
    accounts: Vec<AccountMeta>,
}

impl AccountRegistry {
    const VERSION: u32 = 1;

    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.registry_file();
        let accounts = match std::fs::read(&path) {
            Ok(bytes) => {
                let file: RegistryFile =
                    serde_json::from_slice(&bytes).map_err(|source| StoreError::Json { path: path.clone(), source })?;
                file.accounts
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        let mut this = Self { path, accounts };
        this.sort();
        Ok(this)
    }

    fn sort(&mut self) {
        self.accounts.sort_by_key(|a| (a.order, a.created_at));
    }

    fn save(&self) -> Result<()> {
        let file = RegistryFile { version: Self::VERSION, accounts: self.accounts.clone() };
        let bytes =
            serde_json::to_vec_pretty(&file).map_err(|source| StoreError::Json { path: self.path.clone(), source })?;
        atomic_write(&self.path, &bytes)
    }

    pub fn accounts(&self) -> &[AccountMeta] {
        &self.accounts
    }

    pub fn get(&self, id: &AccountId) -> Option<&AccountMeta> {
        self.accounts.iter().find(|a| &a.id == id)
    }

    /// Insert a new account at the end of the rail, or replace one with the same id.
    pub fn upsert(&mut self, mut meta: AccountMeta) -> Result<()> {
        if let Some(existing) = self.accounts.iter_mut().find(|a| a.id == meta.id) {
            *existing = meta;
        } else {
            meta.order = self.accounts.iter().map(|a| a.order + 1).max().unwrap_or(0);
            self.accounts.push(meta);
        }
        self.sort();
        self.save()
    }

    /// Apply `f` to one account and persist. Returns the updated value.
    pub fn update(&mut self, id: &AccountId, f: impl FnOnce(&mut AccountMeta)) -> Result<Option<AccountMeta>> {
        let Some(meta) = self.accounts.iter_mut().find(|a| &a.id == id) else { return Ok(None) };
        f(meta);
        let out = meta.clone();
        self.sort();
        self.save()?;
        Ok(Some(out))
    }

    /// Reorder the rail; ids not listed keep their relative order after the listed ones.
    pub fn reorder(&mut self, ids: &[AccountId]) -> Result<()> {
        let base = ids.len() as u32;
        for a in &mut self.accounts {
            a.order = ids.iter().position(|i| i == &a.id).map(|p| p as u32).unwrap_or(base + a.order);
        }
        self.sort();
        for (i, a) in self.accounts.iter_mut().enumerate() {
            a.order = i as u32;
        }
        self.save()
    }

    pub fn remove(&mut self, id: &AccountId) -> Result<Option<AccountMeta>> {
        let Some(pos) = self.accounts.iter().position(|a| &a.id == id) else { return Ok(None) };
        let removed = self.accounts.remove(pos);
        self.save()?;
        Ok(Some(removed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        let mut reg = AccountRegistry::load(&paths).unwrap();
        assert!(reg.accounts().is_empty());

        let a = AccountMeta::new("@me:beeper.com", "https://matrix.beeper.com", AccountKind::Beeper);
        let b = AccountMeta::new("@me:matrix.org", "https://matrix-client.matrix.org", AccountKind::Generic);
        reg.upsert(a.clone()).unwrap();
        reg.upsert(b.clone()).unwrap();
        assert_eq!(b.label, "matrix.org");

        let reg2 = AccountRegistry::load(&paths).unwrap();
        assert_eq!(reg2.accounts().iter().map(|a| a.id).collect::<Vec<_>>(), vec![a.id, b.id]);

        reg.reorder(&[b.id]).unwrap();
        let reg3 = AccountRegistry::load(&paths).unwrap();
        assert_eq!(reg3.accounts()[0].id, b.id);

        reg.update(&a.id, |m| m.enabled = false).unwrap();
        assert!(!AccountRegistry::load(&paths).unwrap().get(&a.id).unwrap().enabled);

        reg.remove(&a.id).unwrap();
        assert_eq!(AccountRegistry::load(&paths).unwrap().accounts().len(), 1);
    }
}
