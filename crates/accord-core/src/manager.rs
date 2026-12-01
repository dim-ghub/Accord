//! [`AccountManager`]: the single entry point the UI talks to.

use std::sync::{atomic::Ordering, Arc, RwLock};

use indexmap::IndexMap;
use matrix_sdk::ruma::OwnedEventId;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tracing::{info, warn};

use accord_store::{AccountId, AccountMeta, AccountRegistry};

use crate::{
    account::{Account, AccountState, AccountSummary},
    auth::{LoginContext, PendingLogin},
    client::{build_client, Server},
    config::BackendConfig,
    inbox::UnifiedInbox,
    notifications::{NotificationResponse, NotificationRouter, NotificationSink},
    rooms::RoomKey,
    session::AccountSecrets,
    Error, Result,
};

/// Events for the UI that are not covered by the inbox / per-account observables.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BackendEvent {
    /// Account added, removed, reordered, renamed, enabled/disabled or profile loaded.
    AccountsChanged,
    AccountStateChanged {
        account: AccountId,
        state: AccountState,
    },
    /// Another device (or user) wants to verify. Resolve with `Account::verification_request`.
    VerificationRequested {
        account: AccountId,
        user_id: String,
        flow_id: String,
    },
    /// The user tapped a notification; the UI should navigate there.
    OpenRoom(RoomKey),
    /// Someone is calling (ringing). `call_id` is set for legacy 1:1 calls, which can be declined.
    IncomingCall {
        room: RoomKey,
        caller: String,
        room_name: String,
        video: bool,
        call_id: Option<String>,
    },
    /// A legacy call was answered, declined or ended (stop ringing for it).
    CallEnded {
        room: RoomKey,
        call_id: String,
    },
    Error {
        account: Option<AccountId>,
        message: String,
    },
}

pub(crate) struct Shared {
    pub config: BackendConfig,
    pub inbox: Arc<UnifiedInbox>,
    pub router: Arc<NotificationRouter>,
    pub events: broadcast::Sender<BackendEvent>,
}

pub struct AccountManager {
    pub(crate) shared: Arc<Shared>,
    registry: tokio::sync::Mutex<AccountRegistry>,
    accounts: RwLock<IndexMap<AccountId, Arc<Account>>>,
}

impl AccountManager {
    /// Load the registry. Call [`Self::restore_all`] next to bring accounts online.
    pub fn new(config: BackendConfig) -> Result<Arc<Self>> {
        let registry = AccountRegistry::load(&config.paths)?;
        let router = NotificationRouter::new(config.notification_coalesce);
        let inbox = Arc::new(UnifiedInbox::default());
        let shared = Arc::new(Shared { config, inbox, router, events: broadcast::channel(256).0 });
        let this = Arc::new(Self { shared, registry: tokio::sync::Mutex::new(registry), accounts: Default::default() });
        this.spawn_read_watcher();
        Ok(this)
    }

    fn spawn_read_watcher(self: &Arc<Self>) {
        let Ok(_) = tokio::runtime::Handle::try_current() else { return };
        let mut rx = self.shared.inbox.subscribe_read();
        let router = self.shared.router.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(read) => router.room_read(&read.0),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }

    // ---- shared services -----------------------------------------------------------------

    pub fn inbox(&self) -> &Arc<UnifiedInbox> {
        &self.shared.inbox
    }

    pub fn notifications(&self) -> &Arc<NotificationRouter> {
        &self.shared.router
    }

    pub fn set_notification_sink(&self, sink: Arc<dyn NotificationSink>) {
        self.shared.router.set_sink(Some(sink));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BackendEvent> {
        self.shared.events.subscribe()
    }

    pub fn config(&self) -> &BackendConfig {
        &self.shared.config
    }

    fn emit(&self, e: BackendEvent) {
        let _ = self.shared.events.send(e);
    }

    // ---- accounts ------------------------------------------------------------------------

    pub fn account(&self, id: &AccountId) -> Result<Arc<Account>> {
        self.accounts.read().unwrap().get(id).cloned().ok_or(Error::UnknownAccount(*id))
    }

    /// Accounts in rail order.
    /// Every account: retry sync now (the app came back to the foreground).
    pub async fn wake_sync(&self) {
        for a in self.accounts() {
            a.wake_sync().await;
        }
    }

    pub fn accounts(&self) -> Vec<Arc<Account>> {
        let mut v: Vec<_> = self.accounts.read().unwrap().values().cloned().collect();
        v.sort_by_key(|a| a.meta().order);
        v
    }

    pub fn summaries(&self) -> Vec<AccountSummary> {
        self.accounts().iter().map(|a| a.summary()).collect()
    }

    /// Restore every account in the registry and start the enabled ones. One account failing
    /// never prevents the others from starting.
    pub async fn restore_all(&self) -> Result<()> {
        let metas: Vec<AccountMeta> = self.registry.lock().await.accounts().to_vec();
        for meta in metas {
            if self.accounts.read().unwrap().contains_key(&meta.id) {
                continue;
            }
            let id = meta.id;
            if let Err(e) = self.restore_one(meta).await {
                warn!(account = %id, "restore failed: {e}");
                self.emit(BackendEvent::Error { account: Some(id), message: e.to_string() });
            }
        }
        self.emit(BackendEvent::AccountsChanged);
        Ok(())
    }

    async fn restore_one(&self, meta: AccountMeta) -> Result<()> {
        let secrets = AccountSecrets::load(&self.shared.config.secrets, meta.id)
            .await?
            .ok_or_else(|| Error::Other("no stored secrets (keyring cleared?)".into()))?;
        let client = build_client(
            &self.shared.config.paths,
            &meta.id,
            Server::Homeserver(&meta.homeserver),
            &secrets.store_key_bytes(),
        )
        .await?;
        let has_session = match secrets.session.clone() {
            Some(s) => {
                client.restore_session(s.into_auth()).await?;
                true
            }
            None => false,
        };
        let account = Account::new(meta, client, self.shared.clone());
        self.accounts.write().unwrap().insert(account.id, account.clone());
        if has_session {
            account.start().await?;
        } else {
            account.state.set(AccountState::NeedsReauth { soft_logout: false });
        }
        Ok(())
    }

    fn login_ctx(&self) -> LoginContext<'_> {
        LoginContext {
            paths: &self.shared.config.paths,
            device_name: &self.shared.config.device_display_name,
            oauth: &self.shared.config.oauth,
            beeper_api: &self.shared.config.beeper_api,
            beeper_app_type: &self.shared.config.beeper_app_type,
            beeper_homeserver: &self.shared.config.beeper_homeserver,
        }
    }

    /// Step 1 of adding an account: `server` is what the user typed (`matrix.org`,
    /// `beeper.com`, `https://example.org`). Inspect `.methods` to pick a flow.
    pub async fn begin_login(&self, server: &str) -> Result<PendingLogin> {
        PendingLogin::start(self.login_ctx(), server).await
    }

    /// Re-authenticate an account whose tokens were revoked. Keeps its device and keys.
    ///
    /// * After a **soft logout** (session expired, device still exists) the same device id is
    ///   reused, so the encryption keys in the local store stay valid.
    /// * After a **hard logout** (the device was removed, e.g. from another client's device
    ///   list) the device and its keys are gone server-side. The local stores are wiped and the
    ///   account signs in as a new device; label, colour, order and settings are kept.
    pub async fn begin_reauth(&self, id: &AccountId) -> Result<PendingLogin> {
        let account = self.account(id)?;
        account.stop().await;
        let meta = account.meta();
        let soft = !matches!(account.state(), AccountState::NeedsReauth { soft_logout: false });
        let (secrets, device) = if soft {
            let secrets = AccountSecrets::load(&self.shared.config.secrets, *id)
                .await?
                .ok_or_else(|| Error::Other("no stored secrets".into()))?;
            (secrets, account.client.device_id().map(|d| d.to_string()))
        } else {
            info!(account = %id, "device was removed on the server; starting over with a new device");
            self.shared.inbox.remove_account(id);
            self.shared.config.paths.wipe_account(id)?;
            // Persist the new store key right away (no session yet), so an abandoned re-login
            // leaves a consistent "needs sign-in" account rather than a store it can't open.
            let fresh = AccountSecrets::fresh();
            fresh.save(&self.shared.config.secrets, *id).await?;
            (fresh, None)
        };
        PendingLogin::start_reauth(self.login_ctx(), &meta, secrets, device).await
    }

    /// Step 2: after one of the `PendingLogin` methods succeeded.
    pub async fn finish_login(&self, pending: PendingLogin) -> Result<AccountId> {
        if !pending.is_logged_in() {
            return Err(Error::Invalid("login has not completed".into()));
        }
        let session = pending
            .client
            .session()
            .and_then(crate::session::PersistedSession::from_auth)
            .ok_or_else(|| Error::Other("unsupported session type".into()))?;
        let user_id = pending.client.user_id().map(ToString::to_string).unwrap_or_default();

        let existing = self.accounts.read().unwrap().get(&pending.id).cloned();
        let reauth = existing.is_some();
        if !reauth {
            let dup = self.accounts.read().unwrap().values().find(|a| a.meta().user_id == user_id).map(|a| a.id);
            if let Some(existing) = dup {
                // Keep the stores of the account we already have; discard the new device.
                let _ = pending.client.logout().await;
                return Err(Error::AlreadySignedIn { user_id, existing });
            }
        }

        let mut secrets = pending.secrets.clone();
        secrets.session = Some(session);
        secrets.save(&self.shared.config.secrets, pending.id).await?;

        let meta = match &existing {
            Some(a) => a.meta(),
            None => {
                let mut m = AccountMeta::new(user_id.clone(), pending.client.homeserver().to_string(), pending.kind);
                m.id = pending.id;
                m
            }
        };
        self.registry.lock().await.upsert(meta.clone())?;
        pending.done.store(true, Ordering::SeqCst);

        let meta = self.registry.lock().await.get(&pending.id).cloned().unwrap_or(meta);
        let account = Account::new(meta, pending.client.clone(), self.shared.clone());
        if let Some(old) = self.accounts.write().unwrap().insert(account.id, account.clone()) {
            // Dropping the old Account releases its client; its tasks are already stopped.
            drop(old);
        }
        account.start().await?;
        info!(account = %account.id, %user_id, reauth, "signed in");
        self.emit(BackendEvent::AccountsChanged);
        Ok(account.id)
    }

    /// Remove an account. With `logout`, the device is also signed out on the server
    /// (otherwise it is only forgotten locally). All local data and secrets are deleted.
    pub async fn remove(&self, id: &AccountId, logout: bool) -> Result<()> {
        let account = self.account(id)?;
        account.stop().await;
        if logout {
            if let Err(e) = account.client.logout().await {
                warn!(account = %id, "server logout failed (continuing): {e}");
            }
        }
        self.accounts.write().unwrap().shift_remove(id);
        self.shared.inbox.remove_account(id);
        self.shared.router.remove_account(id);
        drop(account);
        self.registry.lock().await.remove(id)?;
        AccountSecrets::delete(&self.shared.config.secrets, *id).await?;
        // Give sqlite a moment to close its pools before deleting the files.
        tokio::task::yield_now().await;
        self.shared.config.paths.wipe_account(id)?;
        self.emit(BackendEvent::AccountsChanged);
        Ok(())
    }

    /// Pause or resume an account (no sync, no notifications, rooms hidden from the inbox).
    pub async fn set_enabled(&self, id: &AccountId, enabled: bool) -> Result<()> {
        let meta = self.update_meta(id, |m| m.enabled = enabled).await?;
        let account = self.account(id)?;
        *account.meta.write().unwrap() = meta;
        if enabled {
            account.start().await?;
        } else {
            account.stop().await;
            account.state.set(AccountState::Disabled);
            self.shared.inbox.remove_account(id);
        }
        self.shared.router.set_policy(*id, account.policy());
        self.emit(BackendEvent::AccountsChanged);
        Ok(())
    }

    /// Change label / colour / notification override.
    pub async fn update_meta(&self, id: &AccountId, f: impl FnOnce(&mut AccountMeta)) -> Result<AccountMeta> {
        let meta = self
            .registry
            .lock()
            .await
            .update(id, |m| {
                let (keep_id, keep_user, keep_hs) = (m.id, m.user_id.clone(), m.homeserver.clone());
                f(m);
                m.id = keep_id;
                m.user_id = keep_user;
                m.homeserver = keep_hs;
            })?
            .ok_or(Error::UnknownAccount(*id))?;
        if let Ok(account) = self.account(id) {
            *account.meta.write().unwrap() = meta.clone();
            self.shared.router.set_policy(*id, account.policy());
        }
        self.emit(BackendEvent::AccountsChanged);
        Ok(meta)
    }

    pub async fn reorder(&self, ids: &[AccountId]) -> Result<()> {
        let mut reg = self.registry.lock().await;
        reg.reorder(ids)?;
        for meta in reg.accounts() {
            if let Ok(a) = self.account(&meta.id) {
                *a.meta.write().unwrap() = meta.clone();
                self.shared.router.set_policy(meta.id, a.policy());
            }
        }
        drop(reg);
        self.emit(BackendEvent::AccountsChanged);
        Ok(())
    }

    // ---- notifications ---------------------------------------------------------------------

    /// Route a notification action (button press / inline reply) to the right account.
    pub fn handle_notification_response(
        &self,
        resp: NotificationResponse,
    ) -> futures_util::future::BoxFuture<'_, Result<()>> {
        use futures_util::FutureExt;
        self.handle_notification_response_inner(resp).boxed()
    }

    async fn handle_notification_response_inner(&self, resp: NotificationResponse) -> Result<()> {
        match resp {
            NotificationResponse::Open(key) => {
                self.shared.router.room_read(&key);
                self.emit(BackendEvent::OpenRoom(key));
            }
            NotificationResponse::Dismissed(key) => self.shared.router.room_read(&key),
            NotificationResponse::MarkRead(key) => {
                self.account(&key.account)?.mark_room_read(&key.room).await?;
                self.shared.router.room_read(&key);
            }
            NotificationResponse::Reply { key, text, in_reply_to } => {
                let account = self.account(&key.account)?;
                let tl = account.timeline(&key.room).await?;
                match in_reply_to.and_then(|e| OwnedEventId::try_from(e).ok()) {
                    Some(ev) => tl.reply_text(&text, ev).await?,
                    None => tl.send_text(&text).await?,
                }
                // Replying implies having read the room; failure here must not fail the reply.
                if let Err(e) = account.mark_room_read(&key.room).await {
                    warn!(account = %key.account, "mark read after reply failed: {e}");
                }
                self.shared.router.room_read(&key);
            }
        }
        Ok(())
    }

    /// The device is online again: wake every account's send queue so queued messages go out
    /// now instead of at the next sync error recovery.
    pub async fn resume_send_queues(&self) {
        for a in self.accounts() {
            a.client().send_queue().set_enabled(true).await;
        }
    }

    /// Stop every account (on app exit). Sessions stay stored.
    pub async fn shutdown(&self) {
        for a in self.accounts() {
            a.stop().await;
        }
    }
}
