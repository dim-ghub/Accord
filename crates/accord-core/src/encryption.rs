//! Per-account end-to-end encryption: recovery (secret storage + key backup), cross-signing
//! status and interactive verification.

use futures_util::{FutureExt, StreamExt};
use matrix_sdk::{
    encryption::{
        recovery::RecoveryState,
        verification::{SasState, SasVerification, Verification, VerificationRequest, VerificationRequestState},
    },
    ruma::{events::key::verification::VerificationMethod, UserId},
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
    /// Cancelled locally by the user clicking Cancel.
    UserCancelled,
    Cancelled {
        reason: String,
    },
}

/// Maximum time to wait for the other device at any single verification step before timing out
/// cleanly (Matrix spec recommends cancelling unresponsive verification flows after 2 minutes).
const VERIFICATION_STEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Methods Accord supports: emoji comparison (SAS), showing a QR code for another device to
/// scan and, on Android (which has a camera scanner), scanning theirs.
fn supported_verification_methods() -> Vec<VerificationMethod> {
    let mut m = vec![VerificationMethod::SasV1, VerificationMethod::QrCodeShowV1, VerificationMethod::ReciprocateV1];
    if CAN_SCAN_QR {
        m.push(VerificationMethod::QrCodeScanV1);
    }
    m
}

/// Whether this build can scan QR codes with a camera (Android).
pub const CAN_SCAN_QR: bool = cfg!(target_os = "android");

impl Account {
    /// Accept an incoming verification request advertising only the methods Accord supports.
    pub async fn accept_verification(&self, request: &VerificationRequest) -> Result<()> {
        if !request.we_started() && !request.is_ready() && !request.is_done() && !request.is_cancelled() {
            request.accept_with_methods(supported_verification_methods()).await.map_err(Error::other)?;
        }
        Ok(())
    }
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
        let mut never_cancel = std::future::pending::<()>().fuse();
        loop {
            match state {
                VerificationRequestState::Ready { .. } if request.we_started() => {
                    if let Some(sas) = request.start_sas().await.map_err(Error::other)? {
                        return self.run_sas(sas, &mut confirm, &mut never_cancel).await;
                    }
                }
                VerificationRequestState::Transitioned { verification: Verification::SasV1(sas) } => {
                    return self.run_sas(sas, &mut confirm, &mut never_cancel).await;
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

    /// Like [`Self::run_verification`], also offering QR codes when the other device can scan
    /// them: `show_qr` gets a code for the other device to scan; `want_sas` resolves when the
    /// person picks emoji comparison instead; `confirm_scanned` asks whether the other device says
    /// the scan worked; `cancel` cancels the flow when resolved.
    ///
    /// When the other device cannot scan QR codes (e.g. Accord ↔ Accord) or QR generation fails,
    /// this automatically falls back to emoji (SAS) verification instead of stalling.
    ///
    /// With a camera ([`CAN_SCAN_QR`]) and another device that can show a code, `offer_scan` is
    /// called instead of falling back to emojis, and codes the person scans arrive on `scanned`.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_verification_with_qr<F, Fut, Q, W, C, CF, X, O, S>(
        &self,
        request: VerificationRequest,
        mut confirm: F,
        mut show_qr: Q,
        want_sas: W,
        mut confirm_scanned: C,
        cancel: X,
        mut offer_scan: O,
        mut scanned: S,
    ) -> Result<VerificationOutcome>
    where
        F: FnMut(Vec<SasEmoji>) -> Fut,
        Fut: std::future::Future<Output = bool>,
        Q: FnMut(Vec<u8>),
        W: std::future::Future<Output = ()>,
        C: FnMut() -> CF,
        CF: std::future::Future<Output = bool>,
        X: std::future::Future<Output = ()>,
        O: FnMut(),
        S: futures_util::Stream<Item = Vec<u8>> + Unpin,
    {
        self.accept_verification(&request).await?;
        let mut changes = request.changes();
        let mut state = request.state();
        let mut ready_handled = false;
        let mut fallback_sas: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;
        let want_sas = want_sas.fuse();
        let cancel = cancel.fuse();
        futures_util::pin_mut!(want_sas, cancel);
        loop {
            match state {
                VerificationRequestState::Ready { .. } if !ready_handled => {
                    ready_handled = true;
                    let they_can_scan = request
                        .their_supported_methods()
                        .is_some_and(|m| m.contains(&VerificationMethod::QrCodeScanV1));
                    let mut showed_qr = false;
                    if they_can_scan {
                        if let Ok(Some(qr)) = request.generate_qr_code().await {
                            if let Ok(bytes) = qr.to_bytes() {
                                show_qr(bytes);
                                showed_qr = true;
                            }
                        }
                    }
                    // We can scan and they can show a code: let the person scan it (or pick emojis).
                    let they_can_show = request
                        .their_supported_methods()
                        .is_some_and(|m| m.contains(&VerificationMethod::QrCodeShowV1));
                    let scan_offered = CAN_SCAN_QR && they_can_show;
                    if scan_offered {
                        offer_scan();
                    }
                    if !showed_qr && !scan_offered {
                        if request.we_started() {
                            if let Some(sas) = request.start_sas().await.map_err(Error::other)? {
                                return self.run_sas(sas, &mut confirm, &mut cancel).await;
                            }
                        } else {
                            // Give the requester a brief window to start SAS first; if it doesn't
                            // (e.g. an older client), start SAS from our side.
                            fallback_sas = Some(Box::pin(tokio::time::sleep(std::time::Duration::from_millis(600))));
                        }
                    }
                }
                VerificationRequestState::Transitioned { verification: Verification::SasV1(sas) } => {
                    return self.run_sas(sas, &mut confirm, &mut cancel).await;
                }
                VerificationRequestState::Transitioned { verification: Verification::QrV1(qr) } => {
                    // The other device scanned our code (or we scanned theirs).
                    return Self::run_qr(qr, &mut confirm_scanned, &mut cancel).await;
                }
                VerificationRequestState::Transitioned { .. } => {
                    request.cancel().await.map_err(Error::other)?;
                    return Ok(VerificationOutcome::Cancelled { reason: "unsupported verification method".into() });
                }
                VerificationRequestState::Done => return Ok(VerificationOutcome::Verified),
                VerificationRequestState::Cancelled(info) => {
                    return Ok(VerificationOutcome::Cancelled { reason: info.reason().to_owned() });
                }
                _ => {}
            }
            // Wait for the next state, user choosing emoji, a scanned code, fallback timer,
            // cancellation, or step timeout (so a silently-expired remote device never hangs the UI).
            let step_timeout = tokio::time::sleep(VERIFICATION_STEP_TIMEOUT).fuse();
            futures_util::pin_mut!(step_timeout);
            let next = futures_util::select_biased! {
                _ = cancel => {
                    let _ = request.cancel().await;
                    return Ok(VerificationOutcome::UserCancelled);
                }
                s = changes.next().fuse() => s,
                code = scanned.next().fuse() => {
                    let Some(code) = code else { continue };
                    let Ok(data) = matrix_sdk::encryption::verification::QrVerificationData::from_bytes(code) else {
                        continue; // Not a verification code: keep scanning.
                    };
                    match request.scan_qr_code(data).await.map_err(Error::other)? {
                        Some(qr) => return Self::run_qr(qr, &mut confirm_scanned, &mut cancel).await,
                        None => continue,
                    }
                }
                _ = want_sas => {
                    if request.we_started() || request.is_ready() {
                        if let Some(sas) = request.start_sas().await.map_err(Error::other)? {
                            return self.run_sas(sas, &mut confirm, &mut cancel).await;
                        }
                    }
                    continue;
                }
                _ = async {
                    match &mut fallback_sas {
                        Some(t) => t.as_mut().await,
                        None => std::future::pending::<()>().await,
                    }
                }.fuse() => {
                    fallback_sas = None;
                    if request.is_ready() {
                        if let Some(sas) = request.start_sas().await.map_err(Error::other)? {
                            return self.run_sas(sas, &mut confirm, &mut cancel).await;
                        }
                    }
                    continue;
                }
                _ = step_timeout => {
                    let _ = request.cancel().await;
                    return Ok(VerificationOutcome::Cancelled {
                        reason: "Timed out waiting for the other device.".into(),
                    });
                }
            };
            state = match next {
                Some(s) => s,
                None => return Ok(VerificationOutcome::Cancelled { reason: "verification stream ended".into() }),
            };
        }
    }

    /// Follow a QR verification to its end: confirm a scan of our code (`confirm_scanned`), or
    /// wait for the other side to confirm ours. Always honours `cancel` and step timeouts.
    async fn run_qr<C, CF, X>(
        qr: matrix_sdk::encryption::verification::QrVerification,
        confirm_scanned: &mut C,
        mut cancel: &mut X,
    ) -> Result<VerificationOutcome>
    where
        C: FnMut() -> CF,
        CF: std::future::Future<Output = bool>,
        X: futures_util::future::FusedFuture<Output = ()> + Unpin,
    {
        use matrix_sdk::encryption::verification::QrVerificationState;
        let mut qr_changes = qr.changes();
        let mut qs = qr.state();
        loop {
            match qs {
                QrVerificationState::Scanned => {
                    let ans = futures_util::select_biased! {
                        _ = cancel => {
                            let _ = qr.cancel().await;
                            return Ok(VerificationOutcome::UserCancelled);
                        }
                        yes = confirm_scanned().fuse() => yes,
                    };
                    if ans {
                        qr.confirm().await.map_err(Error::other)?;
                    } else {
                        qr.cancel().await.map_err(Error::other)?;
                        return Ok(VerificationOutcome::Mismatch);
                    }
                }
                QrVerificationState::Done { .. } => return Ok(VerificationOutcome::Verified),
                QrVerificationState::Cancelled(info) => {
                    return Ok(VerificationOutcome::Cancelled { reason: info.reason().to_owned() });
                }
                _ => {}
            }
            let step_timeout = tokio::time::sleep(VERIFICATION_STEP_TIMEOUT).fuse();
            futures_util::pin_mut!(step_timeout);
            qs = futures_util::select_biased! {
                _ = cancel => {
                    let _ = qr.cancel().await;
                    return Ok(VerificationOutcome::UserCancelled);
                }
                s = qr_changes.next().fuse() => match s {
                    Some(s) => s,
                    None => return Ok(VerificationOutcome::Cancelled { reason: "verification stream ended".into() }),
                },
                _ = step_timeout => {
                    let _ = qr.cancel().await;
                    return Ok(VerificationOutcome::Cancelled {
                        reason: "Timed out waiting for the other device.".into(),
                    });
                }
            };
        }
    }

    async fn run_sas<F, Fut, X>(
        &self,
        sas: SasVerification,
        confirm: &mut F,
        mut cancel: &mut X,
    ) -> Result<VerificationOutcome>
    where
        F: FnMut(Vec<SasEmoji>) -> Fut,
        Fut: std::future::Future<Output = bool>,
        X: futures_util::future::FusedFuture<Output = ()> + Unpin,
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
                    let ans = futures_util::select_biased! {
                        _ = cancel => {
                            let _ = sas.cancel().await;
                            return Ok(VerificationOutcome::UserCancelled);
                        }
                        yes = confirm(emojis).fuse() => yes,
                    };
                    if ans {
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
            let step_timeout = tokio::time::sleep(VERIFICATION_STEP_TIMEOUT).fuse();
            futures_util::pin_mut!(step_timeout);
            state = futures_util::select_biased! {
                _ = cancel => {
                    let _ = sas.cancel().await;
                    return Ok(VerificationOutcome::UserCancelled);
                }
                s = changes.next().fuse() => match s {
                    Some(s) => s,
                    None => return Ok(VerificationOutcome::Cancelled { reason: "verification stream ended".into() }),
                },
                _ = step_timeout => {
                    let _ = sas.cancel().await;
                    return Ok(VerificationOutcome::Cancelled {
                        reason: "Timed out waiting for the other device.".into(),
                    });
                }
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
        retry_transport(|| identity.request_verification_with_methods(supported_verification_methods())).await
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
        retry_transport(|| identity.request_verification_with_methods(supported_verification_methods())).await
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

/// Someone in a room whose identity changed since you last saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityWarning {
    pub user_id: String,
    pub name: String,
    /// You had verified them; the new identity isn't verified.
    pub was_verified: bool,
}

impl Account {
    /// People in `room` whose identity changed, as the list changes (empty when all is well).
    pub async fn identity_warnings(
        &self,
        room: &matrix_sdk::ruma::RoomId,
    ) -> Result<impl futures_util::Stream<Item = Vec<IdentityWarning>> + use<>> {
        use matrix_sdk_base::crypto::IdentityState;
        let r = self.room(room)?;
        let changes = r.subscribe_to_identity_status_changes().await?;
        Ok(async_stream::stream! {
            let mut current: Vec<IdentityWarning> = Vec::new();
            futures_util::pin_mut!(changes);
            while let Some(batch) = changes.next().await {
                for change in batch {
                    let id = change.user_id.to_string();
                    current.retain(|w| w.user_id != id);
                    let was_verified = match change.changed_to {
                        IdentityState::PinViolation => false,
                        IdentityState::VerificationViolation => true,
                        _ => continue,
                    };
                    let name = match r.get_member_no_sync(&change.user_id).await {
                        Ok(Some(m)) => m.name().to_owned(),
                        _ => change.user_id.localpart().to_owned(),
                    };
                    current.push(IdentityWarning { user_id: id, name, was_verified });
                }
                yield current.clone();
            }
        })
    }

    /// Accept someone's new identity (or, for a verified person, withdraw the verification so
    /// the warning stops until you verify them again).
    pub async fn acknowledge_identity(&self, user: &str) -> Result<()> {
        let user = matrix_sdk::ruma::UserId::parse(user).map_err(Error::other)?;
        let Some(identity) = self.client.encryption().get_user_identity(&user).await.map_err(Error::other)? else {
            return Ok(());
        };
        if identity.has_verification_violation() {
            identity.withdraw_verification().await.map_err(Error::other)?;
        } else {
            identity.pin().await.map_err(Error::other)?;
        }
        Ok(())
    }
}

/// Run a request, trying twice more when it fails in transport (no reply at all): on phones the
/// first request after the app was in the background often goes out on a connection the
/// system already dropped. Errors carry their causes.
async fn retry_transport<T, F, Fut>(mut f: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<
        Output = std::result::Result<T, matrix_sdk::encryption::identities::RequestVerificationError>,
    >,
{
    use matrix_sdk::encryption::identities::RequestVerificationError as E;
    let mut attempt = 0;
    loop {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) => {
                let transport = matches!(&e, E::Sdk(matrix_sdk::Error::Http(h)) if h.as_client_api_error().is_none());
                attempt += 1;
                if !transport || attempt >= 3 {
                    return Err(Error::chained(&e));
                }
                tokio::time::sleep(std::time::Duration::from_millis(500 * attempt)).await;
            }
        }
    }
}

/// Where linking a new device (MSC4108) is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDeviceStep {
    /// Type this two-digit code on the new device.
    ShowCheckCode(u8),
    /// Approve the new sign-in on the account page (opened in the browser).
    Approve(String),
    /// Sending the encryption keys to the new device.
    Finishing,
}

impl Account {
    /// Sign in a new device by scanning the QR code it shows (MSC4108): this device grants it
    /// access, then sends it the cross-signing and backup keys, so it is verified straight away.
    pub async fn link_new_device(
        &self,
        qr: &[u8],
        steps: tokio::sync::mpsc::UnboundedSender<LinkDeviceStep>,
    ) -> Result<()> {
        use futures_util::StreamExt;
        use matrix_sdk::authentication::oauth::qrcode::{GrantLoginProgress, QrCodeData};
        let data = QrCodeData::from_bytes(qr).map_err(|e| Error::Invalid(e.to_string()))?;
        let grant = self.client.oauth().grant_login_with_qr_code().scan(&data);
        let mut progress = grant.subscribe_to_progress();
        let watcher = tokio::spawn(async move {
            while let Some(state) = progress.next().await {
                match state {
                    GrantLoginProgress::EstablishingSecureChannel(p) => {
                        let _ = steps.send(LinkDeviceStep::ShowCheckCode(p.check_code));
                    }
                    GrantLoginProgress::WaitingForAuth { verification_uri, continuation_sender } => {
                        let _ = steps.send(LinkDeviceStep::Approve(verification_uri.to_string()));
                        // The app opens the page in the browser; carry on waiting for approval.
                        let _ = continuation_sender.confirm().await;
                    }
                    GrantLoginProgress::SyncingSecrets => {
                        let _ = steps.send(LinkDeviceStep::Finishing);
                    }
                    GrantLoginProgress::Done => break,
                    GrantLoginProgress::Starting => {}
                }
            }
        });
        let res = grant.await;
        watcher.abort();
        res.map_err(|e| Error::Other(e.to_string()))
    }
}
