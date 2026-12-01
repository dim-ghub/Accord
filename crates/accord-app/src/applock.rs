//! App lock: a PIN (stored as a salted PBKDF2 hash in the secret store, never in prefs) and
//! the timeout after which Accord asks for it again.

use std::time::Duration;

use accord_store::{AccountId, SecretStore};
use sha2::Sha256;

/// The secret-store slot for the PIN hash (not an account).
const SLOT: &str = "00000000-0000-4000-8000-0000000a10c0";
const ROUNDS: u32 = 120_000;

/// Timeouts offered in Settings: (seconds, label).
pub const TIMEOUTS: [(u64, &str); 4] = [(0, "Immediately"), (60, "1 min"), (300, "5 min"), (900, "15 min")];

fn slot() -> AccountId {
    SLOT.parse().expect("valid slot id")
}

fn derive(pin: &str, salt: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(pin.as_bytes(), salt, ROUNDS, &mut out);
    out
}

/// A PIN is 4 to 12 digits.
pub fn valid_pin(pin: &str) -> bool {
    (4..=12).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Salt (16 bytes) followed by the derived key (32 bytes).
pub fn hash_pin(pin: &str) -> Vec<u8> {
    let salt: [u8; 16] = rand::random();
    let mut out = salt.to_vec();
    out.extend_from_slice(&derive(pin, &salt));
    out
}

/// Whether `pin` matches a stored [`hash_pin`] record (constant-time comparison).
pub fn check_pin(pin: &str, record: &[u8]) -> bool {
    if record.len() != 48 {
        return false;
    }
    let (salt, want) = record.split_at(16);
    let got = derive(pin, salt);
    got.iter().zip(want).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

pub fn has_pin(secrets: &dyn SecretStore) -> bool {
    secrets.get(&slot()).ok().flatten().is_some_and(|r| r.len() == 48)
}

pub fn set_pin(secrets: &dyn SecretStore, pin: &str) -> accord_store::Result<()> {
    secrets.set(&slot(), &hash_pin(pin))
}

pub fn clear_pin(secrets: &dyn SecretStore) -> accord_store::Result<()> {
    secrets.delete(&slot())
}

pub fn verify(secrets: &dyn SecretStore, pin: &str) -> bool {
    secrets.get(&slot()).ok().flatten().is_some_and(|r| check_pin(pin, &r))
}

/// Whether coming back after `away` in the background needs the PIN again.
pub fn should_lock(enabled: bool, timeout_secs: u64, away: Duration) -> bool {
    enabled && away >= Duration::from_secs(timeout_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins() {
        assert!(valid_pin("1234"));
        assert!(!valid_pin("12a4"));
        assert!(!valid_pin("123"));
        let r = hash_pin("2468");
        assert!(check_pin("2468", &r));
        assert!(!check_pin("2469", &r));
        assert_ne!(hash_pin("2468"), r, "salted");
    }

    #[test]
    fn store_round_trip() {
        let s = accord_store::MemorySecretStore::default();
        assert!(!has_pin(&s));
        set_pin(&s, "0000").unwrap();
        assert!(has_pin(&s) && verify(&s, "0000") && !verify(&s, "1111"));
        clear_pin(&s).unwrap();
        assert!(!has_pin(&s));
    }

    #[test]
    fn timeouts() {
        assert!(should_lock(true, 0, Duration::ZERO));
        assert!(!should_lock(true, 60, Duration::from_secs(59)));
        assert!(should_lock(true, 60, Duration::from_secs(60)));
        assert!(!should_lock(false, 0, Duration::from_secs(999)));
    }
}
