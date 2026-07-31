//! Secret storage.
//!
//! Each account has exactly one secret blob (opaque bytes, JSON produced by `accord-core`)
//! holding its access/refresh tokens, OAuth client id and the passphrase that encrypts its
//! sqlite stores. Nothing secret is ever written to `accounts.json`.
//!
//! All implementations are blocking; async callers should use `spawn_blocking`.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use matrix_sdk_store_encryption::StoreCipher;
use serde::{Deserialize, Serialize};

use crate::{atomic_write, AccountId, Result, StoreError};

/// Which backend is in use, so the UI can warn when secrets are not in an OS-managed vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretStoreKind {
    /// freedesktop Secret Service (GNOME Keyring, KWallet, KeePassXC…).
    SecretService,
    /// Android Keystore-backed SharedPreferences.
    AndroidKeystore,
    /// File encrypted with a user passphrase (fallback when no vault is available).
    EncryptedFile,
    /// In-memory only; tests.
    Memory,
}

pub trait SecretStore: Send + Sync + 'static {
    fn kind(&self) -> SecretStoreKind;
    fn get(&self, id: &AccountId) -> Result<Option<Vec<u8>>>;
    fn set(&self, id: &AccountId, secret: &[u8]) -> Result<()>;
    fn delete(&self, id: &AccountId) -> Result<()>;
}

// ---------------------------------------------------------------------------------------------
// OS keyring (Secret Service on Linux, Keystore on Android)

const SERVICE: &str = "dev.accord.Accord";

pub struct KeyringSecretStore {
    store: Arc<keyring_core::CredentialStore>,
    kind: SecretStoreKind,
}

fn kr_err(e: keyring_core::Error) -> StoreError {
    StoreError::Secret(e.to_string())
}

/// Run a keyring call on a fresh OS thread with no async runtime attached.
///
/// Platform stores block internally (D-Bus round trips via `zbus`'s blocking API, JNI on
/// Android). Some of those blocking shims start their own runtime and panic when called from a
/// thread that already belongs to tokio, including `spawn_blocking` threads. Keyring calls are
/// rare (startup, token refresh, login), so a short-lived thread per call is cheap and makes
/// this store safe to call from anywhere.
fn off_runtime<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| s.spawn(f).join().expect("keyring thread panicked"))
}

impl KeyringSecretStore {
    /// Connect to the platform vault. Fails when none is reachable (e.g. no Secret Service
    /// daemon on a minimal Linux install); callers should then fall back to
    /// [`EncryptedFileSecretStore`].
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    pub fn platform() -> Result<Self> {
        let store = off_runtime(zbus_secret_service_keyring_store::Store::new).map_err(kr_err)?;
        let this = Self { store, kind: SecretStoreKind::SecretService };
        this.probe()?;
        Ok(this)
    }

    /// Android: the app must have initialised `ndk-context` first (see
    /// `android-native-keyring-store` docs; GPUI/android-activity do this already).
    #[cfg(target_os = "android")]
    pub fn platform() -> Result<Self> {
        let store = off_runtime(android_native_keyring_store::Store::new).map_err(kr_err)?;
        Ok(Self { store, kind: SecretStoreKind::AndroidKeystore })
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub fn platform() -> Result<Self> {
        Err(StoreError::Secret("no supported platform keyring".into()))
    }

    /// Use any keyring-core store (e.g. `keyring_core::mock` in tests).
    pub fn with_store(store: Arc<keyring_core::CredentialStore>, kind: SecretStoreKind) -> Self {
        Self { store, kind }
    }

    /// Make sure the vault actually answers (it may be locked or absent).
    #[allow(dead_code)]
    fn probe(&self) -> Result<()> {
        off_runtime(|| {
            let entry = keyring_core::Entry::new_in_store(&self.store, SERVICE, "probe").map_err(kr_err)?;
            match entry.get_secret() {
                Ok(_) | Err(keyring_core::Error::NoEntry) => Ok(()),
                Err(e) => Err(kr_err(e)),
            }
        })
    }

    fn entry(&self, id: &AccountId) -> Result<keyring_core::Entry> {
        keyring_core::Entry::new_in_store(&self.store, SERVICE, &id.to_string()).map_err(kr_err)
    }
}

impl SecretStore for KeyringSecretStore {
    fn kind(&self) -> SecretStoreKind {
        self.kind
    }

    fn get(&self, id: &AccountId) -> Result<Option<Vec<u8>>> {
        off_runtime(|| match self.entry(id)?.get_secret() {
            Ok(s) => Ok(Some(s)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(kr_err(e)),
        })
    }

    fn set(&self, id: &AccountId, secret: &[u8]) -> Result<()> {
        off_runtime(|| self.entry(id)?.set_secret(secret).map_err(kr_err))
    }

    fn delete(&self, id: &AccountId) -> Result<()> {
        off_runtime(|| match self.entry(id)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(kr_err(e)),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Encrypted file fallback

#[derive(Serialize, Deserialize, Default)]
struct SecretsFile {
    /// `StoreCipher` exported under the user's passphrase (PBKDF2 + ChaCha20-Poly1305).
    cipher: Vec<u8>,
    entries: BTreeMap<String, Vec<u8>>,
}

/// Secrets in a single file, encrypted with a key derived from a user passphrase.
pub struct EncryptedFileSecretStore {
    path: PathBuf,
    inner: Mutex<(StoreCipher, SecretsFile)>,
}

impl EncryptedFileSecretStore {
    /// Open (or create) the file. A wrong passphrase is reported as an error.
    pub fn open(path: impl Into<PathBuf>, passphrase: &str) -> Result<Self> {
        Self::open_inner(path.into(), passphrase, false)
    }

    /// Fast key derivation; only for tests.
    #[doc(hidden)]
    pub fn open_insecure_for_tests(path: impl Into<PathBuf>, passphrase: &str) -> Result<Self> {
        Self::open_inner(path.into(), passphrase, true)
    }

    fn open_inner(path: PathBuf, passphrase: &str, fast: bool) -> Result<Self> {
        let enc = |e: matrix_sdk_store_encryption::Error| StoreError::Secret(e.to_string());
        let (cipher, file) = match std::fs::read(&path) {
            Ok(bytes) => {
                let file: SecretsFile =
                    serde_json::from_slice(&bytes).map_err(|source| StoreError::Json { path: path.clone(), source })?;
                let cipher = StoreCipher::import(passphrase, &file.cipher)
                    .map_err(|_| StoreError::Secret("wrong passphrase for secrets file".into()))?;
                (cipher, file)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cipher = StoreCipher::new().map_err(enc)?;
                let exported =
                    if fast { cipher._insecure_export_fast_for_testing(passphrase) } else { cipher.export(passphrase) }
                        .map_err(enc)?;
                (cipher, SecretsFile { cipher: exported, entries: BTreeMap::new() })
            }
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        let this = Self { path, inner: Mutex::new((cipher, file)) };
        this.flush(&this.inner.lock().unwrap().1)?;
        Ok(this)
    }

    fn flush(&self, file: &SecretsFile) -> Result<()> {
        let bytes = serde_json::to_vec(file).map_err(|source| StoreError::Json { path: self.path.clone(), source })?;
        atomic_write(&self.path, &bytes)
    }
}

impl SecretStore for EncryptedFileSecretStore {
    fn kind(&self) -> SecretStoreKind {
        SecretStoreKind::EncryptedFile
    }

    fn get(&self, id: &AccountId) -> Result<Option<Vec<u8>>> {
        let guard = self.inner.lock().unwrap();
        let (cipher, file) = &*guard;
        file.entries
            .get(&id.to_string())
            .map(|v| cipher.decrypt_value::<Vec<u8>>(v).map_err(|e| StoreError::Secret(e.to_string())))
            .transpose()
    }

    fn set(&self, id: &AccountId, secret: &[u8]) -> Result<()> {
        let mut guard = self.inner.lock().unwrap();
        let (cipher, file) = &mut *guard;
        let v = cipher.encrypt_value(&secret.to_vec()).map_err(|e| StoreError::Secret(e.to_string()))?;
        file.entries.insert(id.to_string(), v);
        self.flush(file)
    }

    fn delete(&self, id: &AccountId) -> Result<()> {
        let mut guard = self.inner.lock().unwrap();
        if guard.1.entries.remove(&id.to_string()).is_some() {
            self.flush(&guard.1)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Memory

#[derive(Default)]
pub struct MemorySecretStore(Mutex<BTreeMap<AccountId, Vec<u8>>>);

impl SecretStore for MemorySecretStore {
    fn kind(&self) -> SecretStoreKind {
        SecretStoreKind::Memory
    }
    fn get(&self, id: &AccountId) -> Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set(&self, id: &AccountId, secret: &[u8]) -> Result<()> {
        self.0.lock().unwrap().insert(*id, secret.to_vec());
        Ok(())
    }
    fn delete(&self, id: &AccountId) -> Result<()> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exercise(store: &dyn SecretStore) {
        let a = AccountId::new();
        let b = AccountId::new();
        assert_eq!(store.get(&a).unwrap(), None);
        store.set(&a, b"token-a").unwrap();
        store.set(&b, b"token-b").unwrap();
        assert_eq!(store.get(&a).unwrap().as_deref(), Some(&b"token-a"[..]));
        store.delete(&a).unwrap();
        store.delete(&a).unwrap();
        assert_eq!(store.get(&a).unwrap(), None);
        assert_eq!(store.get(&b).unwrap().as_deref(), Some(&b"token-b"[..]));
    }

    #[test]
    fn memory() {
        exercise(&MemorySecretStore::default());
    }

    #[test]
    fn keyring_calls_work_inside_a_runtime() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let store = keyring_core::mock::Store::new().unwrap();
            let s = KeyringSecretStore::with_store(store, SecretStoreKind::Memory);
            exercise(&s);
            let s = std::sync::Arc::new(s);
            tokio::task::spawn_blocking(move || exercise(&*s)).await.unwrap();
        });
    }

    /// Needs a running Secret Service: `dbus-run-session -- sh -c 'echo -n pw | gnome-keyring-daemon
    /// --unlock --components=secrets; cargo test -p accord-store -- --ignored'`.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    #[test]
    #[ignore]
    fn real_secret_service_inside_runtime() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let s = std::sync::Arc::new(KeyringSecretStore::platform().expect("secret service"));
            exercise(&*s);
            tokio::task::spawn_blocking(move || exercise(&*s)).await.unwrap();
        });
    }

    #[test]
    fn keyring_mock() {
        let store = keyring_core::mock::Store::new().unwrap();
        exercise(&KeyringSecretStore::with_store(store, SecretStoreKind::Memory));
    }

    #[test]
    fn encrypted_file_persists_and_rejects_wrong_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.enc");
        let id = AccountId::new();
        {
            let s = EncryptedFileSecretStore::open_insecure_for_tests(&path, "hunter2").unwrap();
            exercise(&s);
            s.set(&id, b"persist me").unwrap();
        }
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(10).any(|w| w == b"persist me"), "plaintext leaked to disk");
        let s = EncryptedFileSecretStore::open_insecure_for_tests(&path, "hunter2").unwrap();
        assert_eq!(s.get(&id).unwrap().as_deref(), Some(&b"persist me"[..]));
        assert!(EncryptedFileSecretStore::open_insecure_for_tests(&path, "wrong").is_err());
    }
}
