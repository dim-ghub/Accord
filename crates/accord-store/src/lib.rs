//! Persistence primitives for Accord that do not depend on the Matrix SDK:
//!
//! * [`AccountId`] / [`AccountMeta`]: the non-secret description of a signed-in account.
//! * [`AccountRegistry`]: the `accounts.json` file listing every account, written atomically.
//! * [`Paths`]: the on-disk layout (per-account store and cache directories).
//! * [`SecretStore`]: where tokens and store passphrases live (OS keyring, Android Keystore,
//!   or a passphrase-encrypted file as a fallback).

mod paths;
mod registry;
mod secrets;

pub use paths::Paths;
pub use registry::{AccountId, AccountKind, AccountMeta, AccountRegistry, NotificationOverride};
pub use secrets::{EncryptedFileSecretStore, KeyringSecretStore, MemorySecretStore, SecretStore, SecretStoreKind};

/// Errors produced by this crate.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("I/O error on {path}: {source}")]
    Io { path: std::path::PathBuf, source: std::io::Error },
    #[error("malformed JSON in {path}: {source}")]
    Json { path: std::path::PathBuf, source: serde_json::Error },
    #[error("secret store error: {0}")]
    Secret(String),
    #[error("no platform data directory could be determined; pass paths explicitly")]
    NoPlatformDirs,
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Write `bytes` to `path` atomically: write a sibling temp file, fsync, rename over.
pub(crate) fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let io = |source| StoreError::Io { path: path.to_owned(), source };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(io)?;
        }
        f.write_all(bytes).map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    std::fs::rename(&tmp, path).map_err(io)
}
