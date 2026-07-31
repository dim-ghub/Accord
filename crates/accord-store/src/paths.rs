use std::path::{Path, PathBuf};

use crate::{AccountId, Result, StoreError};

/// On-disk layout.
///
/// ```text
/// <data>/accounts.json
/// <data>/accounts/<AccountId>/        matrix-sdk state + crypto + event cache (sqlite)
/// <data>/secrets.enc                  only when the encrypted-file secret store is used
/// <cache>/accounts/<AccountId>/       media cache and other disposable data
/// <state>/logs/                       rotating logs
/// ```
#[derive(Debug, Clone)]
pub struct Paths {
    pub data: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
}

impl Paths {
    /// Explicit paths. Android must use this: the app passes `Context.getFilesDir()` and
    /// `Context.getCacheDir()` through JNI.
    pub fn new(data: impl Into<PathBuf>, cache: impl Into<PathBuf>) -> Self {
        let data = data.into();
        let state = data.join("state");
        Self { data, cache: cache.into(), state }
    }

    /// XDG locations on Linux (`~/.local/share/accord`, `~/.cache/accord`, `~/.local/state/accord`).
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    pub fn platform_default() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("dev", "accord", "accord").ok_or(StoreError::NoPlatformDirs)?;
        Ok(Self {
            data: dirs.data_dir().to_owned(),
            cache: dirs.cache_dir().to_owned(),
            state: dirs.state_dir().unwrap_or(dirs.data_dir()).to_owned(),
        })
    }

    #[cfg(not(all(target_os = "linux", not(target_os = "android"))))]
    pub fn platform_default() -> Result<Self> {
        Err(StoreError::NoPlatformDirs)
    }

    /// Single-directory layout, handy for tests and portable installs.
    pub fn under(root: &Path) -> Self {
        Self { data: root.join("data"), cache: root.join("cache"), state: root.join("state") }
    }

    pub fn registry_file(&self) -> PathBuf {
        self.data.join("accounts.json")
    }

    pub fn secrets_file(&self) -> PathBuf {
        self.data.join("secrets.enc")
    }

    pub fn account_store_dir(&self, id: &AccountId) -> PathBuf {
        self.data.join("accounts").join(id.to_string())
    }

    pub fn account_cache_dir(&self, id: &AccountId) -> PathBuf {
        self.cache.join("accounts").join(id.to_string())
    }

    pub fn log_dir(&self) -> PathBuf {
        self.state.join("logs")
    }

    /// Delete every file belonging to one account.
    pub fn wipe_account(&self, id: &AccountId) -> Result<()> {
        for dir in [self.account_store_dir(id), self.account_cache_dir(id)] {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(StoreError::Io { path: dir, source }),
            }
        }
        Ok(())
    }
}
