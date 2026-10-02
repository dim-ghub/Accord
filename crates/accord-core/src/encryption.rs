//! Per-account end-to-end encryption: recovery (secret storage + key backup), cross-signing
//! status and interactive verification.

use futures_util::StreamExt;
use matrix_sdk::{
    encryption::{
        recovery::RecoveryState,
        verification::{SasState, SasVerification, Verification, VerificationRequest, VerificationRequestState},
    },
    ruma::UserId,
};
use serde::{Deserialize, Serialize};

use crate::{account::Account, Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryStatus {
    Unknown,
    /// Secret storage and backup are set up and this device has the secrets.
    Enabled,
    /// No recovery set up on this account.
    Disabled,
    /// Set up on the account, but this device is missing secrets: ask for the recovery key.
    Incomplete,
}

impl From<RecoveryState> for RecoveryStatus {
    fn from(s: RecoveryState) -> Self {
        match s {
            RecoveryState::Enabled => Self::Enabled,
            RecoveryState::Disabled => Self::Disabled,
            RecoveryState::Incomplete => Self::Incomplete,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptionStatus {
    pub recovery: RecoveryStatus,
    pub cross_signing_complete: bool,
    /// This device is signed by the account's self-signing key.
    pub device_verified: bool,
    pub backup_enabled: bool,
    /// Other devices exist to verify against (otherwise only the recovery key can help).
    pub has_devices_to_verify_against: bool,
}

impl EncryptionStatus {
    /// Should the UI nag ("Verify this device to read encrypted history")?
    pub fn needs_attention(&self) -> bool {
        !self.device_verified || self.recovery == RecoveryStatus::Incomplete
    }
}

/// One emoji of the short authentication string, as both sides display it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SasEmoji {
    pub symbol: String,
    pub description: String,
}

/// How a verification ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationOutcome {
    Verified,
    /// The user said the emojis did not match.
    Mismatch,
    Cancelled {
        reason: String,
    },
}

impl Account {
    /// Drive a verification request (ours or another device's) through emoji (SAS)
    /// verification. `confirm` is called once with the seven emojis and returns whether they
    /// match what the other device shows. UI-agnostic: the CLI prompts on stdin, the app shows
    /// a dialog.
    pub async fn run_verification<F, Fut>(
        &self,
        request: VerificationRequest,
        mut confirm: F,
    ) -> Result<VerificationOutcome>
    where
        F: FnMut(Vec<SasEmoji>) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        if !request.we_started() && !request.is_ready() && !request.is_done() && !request.is_cancelled() {
            request.accept().await.map_err(Error::other)?;
        }
        let mut changes = request.changes();
        let mut state = request.state();
        loop {
            match state {
                VerificationRequestState::Ready { .. } if request.we_started() => {
                    if let Some(sas) = request.start_sas().await.map_err(Error::other)? {
                        return self.run_sas(sas, &mut confirm).await;
                    }
                }
                VerificationRequestState::Transitioned { verification: Verification::SasV1(sas) } => {
                    return self.run_sas(sas, &mut confirm).await;
                }
                VerificationRequestState::Transitioned { .. } => {
                    request.cancel().await.map_err(Error::other)?;
                    return Ok(VerificationOutcome::Cancelled {
                        reason: "only emoji verification is supported".into(),
                    });
                }
                VerificationRequestState::Done => return Ok(VerificationOutcome::Verified),
                VerificationRequestState::Cancelled(info) => {
                    return Ok(VerificationOutcome::Cancelled { reason: info.reason().to_owned() });
                }
                _ => {}
            }
            state = match changes.next().await {
                Some(s) => s,
                None => return Ok(VerificationOutcome::Cancelled { reason: "verification stream ended".into() }),
            };
        }
    }

    async fn run_sas<F, Fut>(&self, sas: SasVerification, confirm: &mut F) -> Result<VerificationOutcome>
    where
        F: FnMut(Vec<SasEmoji>) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        if !sas.we_started() {
            sas.accept().await.map_err(Error::other)?;
        }
        let mut changes = sas.changes();
        let mut state = sas.state();
        let mut asked = false;
        loop {
            match state {
                SasState::KeysExchanged { .. } if !asked => {
                    asked = true;
                    let emojis = sas
                        .emoji()
                        .map(|e| {
                            e.iter()
                                .map(|e| SasEmoji {
                                    symbol: e.symbol.to_owned(),
                                    description: e.description.to_owned(),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if confirm(emojis).await {
                        sas.confirm().await.map_err(Error::other)?;
                    } else {
                        sas.mismatch().await.map_err(Error::other)?;
                        return Ok(VerificationOutcome::Mismatch);
                    }
                }
                SasState::Done { .. } => return Ok(VerificationOutcome::Verified),
                SasState::Cancelled(info) => {
                    return Ok(VerificationOutcome::Cancelled { reason: info.reason().to_owned() })
                }
                _ => {}
            }
            state = match changes.next().await {
                Some(s) => s,
                None => return Ok(VerificationOutcome::Cancelled { reason: "verification stream ended".into() }),
            };
        }
    }

    pub async fn encryption_status(&self) -> Result<EncryptionStatus> {
        let enc = self.client.encryption();
        enc.wait_for_e2ee_initialization_tasks().await;
        let cs = enc.cross_signing_status().await;
        let device_verified = match enc.get_own_device().await.map_err(Error::other)? {
            Some(d) => d.is_cross_signed_by_owner(),
            None => false,
        };
        Ok(EncryptionStatus {
            recovery: enc.recovery().state().into(),
            cross_signing_complete: cs.is_some_and(|s| s.has_master && s.has_self_signing && s.has_user_signing),
            device_verified,
            backup_enabled: enc.backups().are_enabled().await,
            has_devices_to_verify_against: enc.has_devices_to_verify_against().await.unwrap_or(false),
        })
    }

    pub fn subscribe_recovery_state(&self) -> impl futures_util::Stream<Item = RecoveryStatus> + use<> {
        use futures_util::StreamExt;
        self.client.encryption().recovery().state_stream().map(RecoveryStatus::from)
    }

    /// Unlock secret storage with a recovery key (or passphrase); this also verifies the device
    /// and downloads the key backup.
    pub async fn recover(&self, recovery_key: &str) -> Result<()> {
        self.client.encryption().recovery().recover(recovery_key.trim()).await?;
        Ok(())
    }

    /// Set up recovery for an account that has none. Returns the recovery key to show once.
    pub async fn enable_recovery(&self, passphrase: Option<&str>) -> Result<String> {
        let recovery = self.client.encryption().recovery();
        let enable = recovery.enable().wait_for_backups_to_upload();
        let key = match passphrase {
            Some(p) => enable.with_passphrase(p).await?,
            None => enable.await?,
        };
        Ok(key)
    }

    /// Rotate the recovery key. Returns the new one.
    pub async fn reset_recovery_key(&self) -> Result<String> {
        Ok(self.client.encryption().recovery().reset_key().await?)
    }

    /// Ask the user's other devices to verify this one.
    pub async fn request_self_verification(&self) -> Result<VerificationRequest> {
        let enc = self.client.encryption();
        let me = self.client.user_id().ok_or_else(|| Error::Other("not logged in".into()))?;
        // Right after startup our own identity may not be in the local store yet: ask the server.
        let identity = match enc.get_user_identity(me).await.map_err(Error::other)? {
            Some(i) => i,
            None => enc
                .request_user_identity(me)
                .await
                .map_err(Error::other)?
                .ok_or_else(|| Error::Other("cross-signing is not set up for this account".into()))?,
        };
        identity.request_verification().await.map_err(Error::other)
    }

    /// Ask another person to verify each other (emoji comparison, in your DM with them).
    pub async fn request_user_verification(&self, user: &str) -> Result<VerificationRequest> {
        let uid = UserId::parse(user).map_err(|e| Error::Invalid(e.to_string()))?;
        let enc = self.client.encryption();
        let identity = match enc.get_user_identity(&uid).await.map_err(Error::other)? {
            Some(i) => i,
            None => enc
                .request_user_identity(&uid)
                .await
                .map_err(Error::other)?
                .ok_or_else(|| Error::Other("they haven't set up encryption keys yet".into()))?,
        };
        identity.request_verification().await.map_err(Error::other)
    }

    /// Resolve a `BackendEvent::VerificationRequested`.
    pub async fn verification_request(&self, user_id: &str, flow_id: &str) -> Option<VerificationRequest> {
        let uid = UserId::parse(user_id).ok()?;
        self.client.encryption().get_verification_request(&uid, flow_id).await
    }

    pub async fn export_room_keys(&self, path: &std::path::Path, passphrase: &str) -> Result<()> {
        self.client.encryption().export_room_keys(path.to_owned(), passphrase, |_| true).await.map_err(Error::other)
    }

    pub async fn import_room_keys(&self, path: &std::path::Path, passphrase: &str) -> Result<()> {
        self.client.encryption().import_room_keys(path.to_owned(), passphrase).await.map_err(Error::other)?;
        Ok(())
    }
}
