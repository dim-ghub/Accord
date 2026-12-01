//! One signed-in account: its client, sync driver and the background tasks that feed the
//! shared inbox and notification router.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use eyeball::{SharedObservable, Subscriber};
use futures_util::StreamExt;
use matrix_sdk::{
    config::SyncSettings,
    deserialized_responses::RawAnySyncOrStrippedTimelineEvent,
    ruma::{
        api::client::state::get_state_events,
        events::{
            key::verification::request::ToDeviceKeyVerificationRequestEvent,
            room::message::{MessageType, OriginalSyncRoomMessageEvent},
            AnyStrippedStateEvent, AnySyncMessageLikeEvent, AnySyncTimelineEvent,
        },
        OwnedRoomId, RoomId,
    },
    sync::Notification,
    Client, Room, SessionChange,
};
use matrix_sdk_ui::{
    spaces::SpaceService,
    sync_service::{State as SyncState, SyncService},
};
use serde::{Deserialize, Serialize};
use tokio::{sync::broadcast::error::RecvError, task::JoinHandle};
use tracing::{debug, info, info_span, warn, Instrument};

use accord_store::{AccountId, AccountKind, AccountMeta};

use crate::{
    bridge::{self, BridgeInfo},
    config::SyncPreference,
    manager::Shared,
    notifications::{AccountPolicy, IncomingNotification, NotificationKind},
    rooms::{self, MessagePreview, RoomKey, RoomNotificationMode, RoomSummary, SummaryExtras},
    session::{AccountSecrets, PersistedSession},
    BackendEvent, Error, Result,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountState {
    /// Restoring or doing the first sync.
    Initialising,
    Syncing,
    /// Network unreachable; retrying automatically.
    Offline,
    /// Tokens were rejected. The account keeps its data; the UI should offer to sign in again.
    NeedsReauth {
        soft_logout: bool,
    },
    /// Paused by the user.
    Disabled,
    /// Unexpected failure; retried with backoff.
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncMode {
    /// Simplified sliding sync (MSC4186) via `matrix-sdk-ui`'s `SyncService`.
    Sliding,
    /// Classic `/v3/sync`.
    Classic,
}

/// Lightweight value for the account rail / manager screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountSummary {
    pub meta: AccountMeta,
    pub state: AccountState,
    pub sync_mode: Option<SyncMode>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct BridgeCache {
    rooms: HashMap<OwnedRoomId, Option<BridgeInfo>>,
}

pub struct Account {
    pub(crate) id: AccountId,
    pub(crate) meta: RwLock<AccountMeta>,
    pub(crate) client: Client,
    pub(crate) state: SharedObservable<AccountState>,
    pub(crate) shared: Arc<Shared>,
    sync_mode: RwLock<Option<SyncMode>>,
    sync_service: tokio::sync::Mutex<Option<Arc<SyncService>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    handlers_registered: AtomicBool,
    pub(crate) first_sync_done: Arc<AtomicBool>,
    started_at_ms: Mutex<u64>,
    previews: Mutex<HashMap<OwnedRoomId, MessagePreview>>,
    bridges: Mutex<BridgeCache>,
    probe_queue: Mutex<Option<tokio::sync::mpsc::UnboundedSender<OwnedRoomId>>>,
    /// Rooms whose member list to load, so they can be named after people (see `refresh_room`).
    member_queue: Mutex<Option<tokio::sync::mpsc::UnboundedSender<OwnedRoomId>>>,
    /// The server answered a link preview with "unrecognized": it has none, so stop asking.
    pub(crate) no_url_previews: std::sync::atomic::AtomicBool,
    /// Cuts a sync retry's wait short (the app came back to the foreground).
    wake: Arc<tokio::sync::Notify>,
    notification_modes: Mutex<HashMap<OwnedRoomId, RoomNotificationMode>>,
    spaces: tokio::sync::OnceCell<SpaceService>,
    profile: Mutex<(Option<String>, Option<String>)>,
    pub(crate) timelines: Mutex<HashMap<OwnedRoomId, Arc<matrix_sdk_ui::timeline::Timeline>>>,
    /// Beeper delivery reports (`com.beeper.message_send_status`) by the message they are about.
    send_status: Mutex<HashMap<String, MessageSendStatus>>,
}

/// Whether a bridged message reached the other network.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageSendStatus {
    /// `SUCCESS`, `PENDING`, `FAIL_RETRIABLE` or `FAIL_PERMANENT`.
    pub status: String,
    pub message: Option<String>,
    /// The network says it was delivered (and read, when it reports that).
    pub delivered: bool,
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or_default()
}

impl Account {
    /// What the bridge said about delivering this message to its network, if anything.
    pub fn send_status(&self, event_id: &str) -> Option<MessageSendStatus> {
        self.send_status.lock().unwrap().get(event_id).cloned()
    }

    pub(crate) fn new(meta: AccountMeta, client: Client, shared: Arc<Shared>) -> Arc<Self> {
        let bridges = std::fs::read(Self::bridge_cache_path_for(&shared, &meta.id))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Arc::new(Self {
            id: meta.id,
            state: SharedObservable::new(if meta.enabled {
                AccountState::Initialising
            } else {
                AccountState::Disabled
            }),
            meta: RwLock::new(meta),
            client,
            shared,
            sync_mode: RwLock::new(None),
            sync_service: Default::default(),
            tasks: Default::default(),
            handlers_registered: AtomicBool::new(false),
            first_sync_done: Arc::new(AtomicBool::new(false)),
            started_at_ms: Mutex::new(now_ms()),
            previews: Default::default(),
            bridges: Mutex::new(bridges),
            probe_queue: Mutex::new(None),
            member_queue: Mutex::new(None),
            no_url_previews: std::sync::atomic::AtomicBool::new(false),
            wake: Arc::new(tokio::sync::Notify::new()),
            notification_modes: Default::default(),
            spaces: Default::default(),
            profile: Default::default(),
            timelines: Default::default(),
            send_status: Default::default(),
        })
    }

    // ---- accessors -----------------------------------------------------------------------

    pub fn id(&self) -> AccountId {
        self.id
    }

    pub fn meta(&self) -> AccountMeta {
        self.meta.read().unwrap().clone()
    }

    pub fn is_beeper(&self) -> bool {
        self.meta.read().unwrap().kind == AccountKind::Beeper
    }

    /// The underlying SDK client, for anything Accord doesn't wrap.
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn state(&self) -> AccountState {
        self.state.get()
    }

    pub fn subscribe_state(&self) -> Subscriber<AccountState> {
        self.state.subscribe()
    }

    /// Wait (up to `timeout`) until the account has finished starting, then fail with
    /// [`Error::NeedsReauth`] if the server rejected its session. Use before user actions so they
    /// get a clear "sign in again" instead of a raw HTTP 401.
    pub async fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let mut sub = self.state.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match self.state() {
                AccountState::NeedsReauth { .. } => return Err(Error::NeedsReauth(self.id)),
                AccountState::Disabled => {
                    return Err(Error::Invalid(format!("account {} is disabled", self.meta().label)))
                }
                AccountState::Initialising => {}
                _ => return Ok(()),
            }
            if tokio::time::timeout_at(deadline, sub.next()).await.ok().flatten().is_none() {
                // Timed out (or stream ended): report the latest state.
                return match self.state() {
                    AccountState::NeedsReauth { .. } => Err(Error::NeedsReauth(self.id)),
                    _ => Ok(()),
                };
            }
        }
    }

    pub fn sync_mode(&self) -> Option<SyncMode> {
        *self.sync_mode.read().unwrap()
    }

    /// The `SyncService` when using sliding sync (gives access to `RoomListService`).
    pub async fn sync_service(&self) -> Option<Arc<SyncService>> {
        self.sync_service.lock().await.clone()
    }

    pub fn summary(&self) -> AccountSummary {
        let (display_name, avatar_url) = self.profile.lock().unwrap().clone();
        AccountSummary { meta: self.meta(), state: self.state(), sync_mode: self.sync_mode(), display_name, avatar_url }
    }

    pub fn key(&self, room: &RoomId) -> RoomKey {
        RoomKey::new(self.id, room.to_owned())
    }

    pub fn room(&self, room: &RoomId) -> Result<Room> {
        self.client.get_room(room).ok_or_else(|| Error::UnknownRoom { account: self.id, room: room.to_string() })
    }

    pub(crate) fn policy(&self) -> AccountPolicy {
        let m = self.meta.read().unwrap();
        AccountPolicy {
            label: m.label.clone(),
            color: m.color,
            order: m.order,
            override_: m.notifications,
            enabled: m.enabled,
        }
    }

    /// The app is in front again: retry a failed or offline sync now instead of after its wait,
    /// and restart a sliding sync the system stopped while the app was frozen.
    pub async fn wake_sync(&self) {
        self.wake.notify_waiters();
        if let Some(s) = self.sync_service.lock().await.clone() {
            use matrix_sdk_ui::sync_service::State;
            if !matches!(s.state().get(), State::Running) {
                s.start().await;
            }
        }
    }

    fn set_state(&self, s: AccountState) {
        if self.state.get() != s {
            debug!(account = %self.id, state = ?s, "account state");
            // Online (again): resend what was queued while offline, including messages kept
            // from an earlier run (the SDK's send queue pauses itself on network errors).
            if s == AccountState::Syncing {
                let client = self.client.clone();
                tokio::spawn(async move { client.send_queue().set_enabled(true).await });
            }
            self.state.set(s.clone());
            let _ = self.shared.events.send(BackendEvent::AccountStateChanged { account: self.id, state: s });
        }
    }

    fn spawn(&self, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        let span = info_span!("account", id = %self.id);
        self.tasks.lock().unwrap().push(tokio::spawn(fut.instrument(span)));
    }

    // ---- lifecycle -----------------------------------------------------------------------

    /// Start syncing and all background tasks. Idempotent.
    pub(crate) async fn start(self: &Arc<Self>) -> Result<()> {
        if !self.meta.read().unwrap().enabled {
            self.set_state(AccountState::Disabled);
            return Ok(());
        }
        if !self.tasks.lock().unwrap().is_empty() {
            return Ok(());
        }
        *self.started_at_ms.lock().unwrap() = now_ms();
        self.set_state(AccountState::Initialising);
        self.shared.router.set_policy(self.id, self.policy());
        self.register_handlers().await;
        self.spawn_session_watcher();
        self.spawn_room_watcher();
        self.spawn_bridge_prober();
        self.spawn_member_loader();
        self.spawn_profile_fetch();
        self.start_sync().await
    }

    /// Stop syncing and every task. Data and session are kept.
    pub(crate) async fn stop(&self) {
        if let Some(sync) = self.sync_service.lock().await.take() {
            sync.stop().await;
        }
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        *self.probe_queue.lock().unwrap() = None;
        *self.member_queue.lock().unwrap() = None;
        self.timelines.lock().unwrap().clear();
    }

    async fn start_sync(self: &Arc<Self>) -> Result<()> {
        let mode = match self.shared.config.sync {
            SyncPreference::ForceClassic => SyncMode::Classic,
            SyncPreference::Auto => {
                let mut versions = self.client.available_sliding_sync_versions().await;
                if versions.is_empty() {
                    // The cached `/versions` may predate the server's sliding sync support (or
                    // come from before login): ask again before settling for classic sync.
                    let _ = self.client.reset_supported_versions().await;
                    versions = self.client.available_sliding_sync_versions().await;
                }
                match versions.into_iter().next() {
                    Some(v) => {
                        self.client.set_sliding_sync_version(v);
                        SyncMode::Sliding
                    }
                    None => SyncMode::Classic,
                }
            }
        };
        info!(account = %self.id, ?mode, "starting sync");
        *self.sync_mode.write().unwrap() = Some(mode);
        match mode {
            SyncMode::Sliding => self.start_sliding().await,
            SyncMode::Classic => {
                self.start_classic();
                Ok(())
            }
        }
    }

    async fn start_sliding(self: &Arc<Self>) -> Result<()> {
        let sync = Arc::new(SyncService::builder(self.client.clone()).with_offline_mode().build().await?);
        let mut states = sync.state();
        sync.start().await;
        *self.sync_service.lock().await = Some(sync.clone());

        let me = Arc::downgrade(self);
        let first = self.first_sync_done.clone();
        let client = self.client.clone();
        let me_first = me.clone();
        self.spawn(async move {
            // The first completed sync response marks "caught up". Until then the account stays
            // `Initialising`, even though the sync service already reports `Running`.
            client.wait_for_sync().await;
            first.store(true, Ordering::SeqCst);
            if let Some(me) = me_first.upgrade() {
                if me.state() == AccountState::Initialising {
                    me.set_state(AccountState::Syncing);
                }
            }
        });
        self.spawn(async move {
            let mut backoff = Duration::from_secs(2);
            while let Some(state) = states.next().await {
                let Some(me) = me.upgrade() else { return };
                match state {
                    SyncState::Running => {
                        backoff = Duration::from_secs(2);
                        if me.first_sync_done.load(Ordering::SeqCst) {
                            me.set_state(AccountState::Syncing)
                        }
                    }
                    SyncState::Offline => me.set_state(AccountState::Offline),
                    SyncState::Idle => {}
                    SyncState::Terminated | SyncState::Error(_) => {
                        if matches!(me.state(), AccountState::NeedsReauth { .. }) {
                            return;
                        }
                        if let SyncState::Error(e) = &state {
                            me.set_state(AccountState::Error(e.to_string()));
                        }
                        let wake = me.wake.clone();
                        tokio::select! {
                            _ = tokio::time::sleep(backoff) => {}
                            _ = wake.notified() => {}
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(120));
                        if let Some(s) = me.sync_service.lock().await.clone() {
                            s.start().await;
                        }
                    }
                }
            }
        });
        Ok(())
    }

    fn start_classic(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let client = self.client.clone();
        let first = self.first_sync_done.clone();
        self.spawn(async move {
            // Default token mode reuses the token persisted in the state store.
            let mut settings = SyncSettings::default().timeout(Duration::from_secs(30));
            let mut backoff = Duration::from_secs(1);
            // Replies we couldn't read, in a row. The same `since` token gets the same reply, so
            // after a few, sync once from scratch to get past it.
            let mut unreadable = 0u32;
            loop {
                match client.sync_once(settings.clone()).await {
                    Ok(resp) => {
                        settings = settings.token(resp.next_batch);
                        first.store(true, Ordering::SeqCst);
                        backoff = Duration::from_secs(1);
                        unreadable = 0;
                        if let Some(me) = me.upgrade() {
                            me.set_state(AccountState::Syncing);
                        } else {
                            return;
                        }
                    }
                    Err(e) => {
                        let Some(me) = me.upgrade() else { return };
                        if matches!(me.state(), AccountState::NeedsReauth { .. }) {
                            return;
                        }
                        let unknown_token = e.as_client_api_error().is_some_and(|c| {
                            matches!(c.error_kind(), Some(matrix_sdk::ruma::api::error::ErrorKind::UnknownToken(_)))
                        });
                        if unknown_token {
                            // The session watcher flips state; stop polling.
                            return;
                        }
                        let deserialization = matches!(
                            e,
                            matrix_sdk::Error::Http(ref h)
                                if matches!(**h, matrix_sdk::HttpError::Api(ref a)
                                    if matches!(**a, matrix_sdk::ruma::api::error::FromHttpResponseError::Deserialization(_)))
                        );
                        if deserialization {
                            unreadable += 1;
                            if unreadable == 3 {
                                tracing::warn!(account = %me.id, "sync replies keep failing to parse; syncing afresh");
                                settings = settings.token(matrix_sdk::config::SyncToken::NoToken);
                            }
                        }
                        let network = !deserialization
                            && matches!(e, matrix_sdk::Error::Http(ref h) if h.as_client_api_error().is_none());
                        me.set_state(if network { AccountState::Offline } else { AccountState::Error(e.to_string()) });
                        let wake = me.wake.clone();
                        drop(me);
                        tokio::select! {
                            _ = tokio::time::sleep(backoff) => {}
                            _ = wake.notified() => {}
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                    }
                }
            }
        });
    }

    // ---- session ---------------------------------------------------------------------------

    pub(crate) async fn persist_session(&self) -> Result<()> {
        let Some(session) = self.client.session().and_then(PersistedSession::from_auth) else { return Ok(()) };
        let mut secrets = AccountSecrets::load(&self.shared.config.secrets, self.id)
            .await?
            .ok_or_else(|| Error::Other("account secrets missing".into()))?;
        secrets.session = Some(session);
        secrets.save(&self.shared.config.secrets, self.id).await
    }

    fn spawn_session_watcher(self: &Arc<Self>) {
        let mut rx = self.client.subscribe_to_session_changes();
        let me = Arc::downgrade(self);
        self.spawn(async move {
            loop {
                let change = match rx.recv().await {
                    Ok(c) => c,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                };
                let Some(me) = me.upgrade() else { return };
                match change {
                    SessionChange::TokensRefreshed => {
                        if let Err(e) = me.persist_session().await {
                            warn!("failed to persist refreshed tokens: {e}");
                        }
                    }
                    SessionChange::UnknownToken(data) => {
                        warn!(soft_logout = data.soft_logout, "access token rejected");
                        me.set_state(AccountState::NeedsReauth { soft_logout: data.soft_logout });
                        if let Some(s) = me.sync_service.lock().await.as_ref() {
                            s.stop().await;
                        }
                    }
                }
            }
        });
    }

    fn spawn_profile_fetch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let client = self.client.clone();
        self.spawn(async move {
            let name = client.account().get_display_name().await.ok().flatten();
            let avatar = client.account().get_avatar_url().await.ok().flatten().map(|u| u.to_string());
            if let Some(me) = me.upgrade() {
                *me.profile.lock().unwrap() = (name, avatar);
                let _ = me.shared.events.send(BackendEvent::AccountsChanged);
            }
        });
    }

    // ---- handlers ------------------------------------------------------------------------

    async fn register_handlers(self: &Arc<Self>) {
        if self.handlers_registered.swap(true, Ordering::SeqCst) {
            return;
        }
        // Live previews.
        let me = Arc::downgrade(self);
        self.client.add_event_handler(move |ev: AnySyncTimelineEvent, room: Room| {
            let me = me.clone();
            async move {
                let Some(me) = me.upgrade() else { return };
                if let Some(p) = rooms::preview_from_event(&ev) {
                    let mut previews = me.previews.lock().unwrap();
                    let newer = previews.get(room.room_id()).is_none_or(|old| old.timestamp_ms <= p.timestamp_ms);
                    if newer {
                        previews.insert(room.room_id().to_owned(), p);
                    }
                }
            }
        });

        // Beeper delivery reports, kept per message for the timeline.
        let me = Arc::downgrade(self);
        self.client.add_event_handler(
            move |raw: matrix_sdk::ruma::serde::Raw<matrix_sdk::ruma::events::AnySyncMessageLikeEvent>| {
                let me = me.clone();
                async move {
                    let Some(me) = me.upgrade() else { return };
                    let Ok(v) = raw.deserialize_as::<serde_json::Value>() else { return };
                    if v.get("type").and_then(|t| t.as_str()) != Some("com.beeper.message_send_status") {
                        return;
                    }
                    let c = &v["content"];
                    let Some(target) = c.pointer("/m.relates_to/event_id").and_then(|e| e.as_str()) else { return };
                    let status = MessageSendStatus {
                        status: c["status"].as_str().unwrap_or("SUCCESS").to_owned(),
                        message: c["message"].as_str().or(c["reason"].as_str()).map(ToOwned::to_owned),
                        delivered: c["delivered_to_users"].as_array().is_some_and(|a| !a.is_empty()),
                    };
                    me.send_status.lock().unwrap().insert(target.to_owned(), status);
                }
            },
        );

        // Calls ringing.
        self.register_call_handler();

        // Verification requests (to-device and in-room).
        let me = Arc::downgrade(self);
        self.client.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
            let me = me.clone();
            async move {
                let Some(me) = me.upgrade() else { return };
                let _ = me.shared.events.send(BackendEvent::VerificationRequested {
                    account: me.id,
                    user_id: ev.sender.to_string(),
                    flow_id: ev.content.transaction_id.to_string(),
                });
            }
        });
        let me = Arc::downgrade(self);
        self.client.add_event_handler(move |ev: OriginalSyncRoomMessageEvent| {
            let me = me.clone();
            async move {
                let Some(me) = me.upgrade() else { return };
                if let MessageType::VerificationRequest(_) = &ev.content.msgtype {
                    if ev.sender != me.client.user_id().map(ToOwned::to_owned).unwrap_or(ev.sender.clone()) {
                        let _ = me.shared.events.send(BackendEvent::VerificationRequested {
                            account: me.id,
                            user_id: ev.sender.to_string(),
                            flow_id: ev.event_id.to_string(),
                        });
                    }
                }
            }
        });

        // Notifications: push rules already evaluated by the SDK for this account.
        let me = Arc::downgrade(self);
        self.client
            .register_notification_handler(move |n: Notification, room: Room, _client: Client| {
                let me = me.clone();
                async move {
                    if let Some(me) = me.upgrade() {
                        me.on_notification(n, room).await;
                    }
                }
            })
            .await;
    }

    async fn on_notification(&self, n: Notification, room: Room) {
        if !n.actions.iter().any(|a| a.should_notify()) {
            return;
        }
        let highlight = n.actions.iter().any(|a| a.is_highlight());
        let sound = n.actions.iter().any(|a| a.sound().is_some());
        let own = self.client.user_id().map(ToString::to_string);
        let Some(mut incoming) = self.notification_from_raw(&room, n.event, highlight, sound).await else { return };
        if Some(&incoming.sender) == own.as_ref() {
            return;
        }
        if self.is_beeper() && rooms::is_beeper_system_room(&room).await {
            return;
        }
        // Don't replay history: before the first sync completes only accept events newer than
        // start; afterwards ignore anything older than 15 minutes (catch-up after sleep is ok).
        let now = now_ms();
        let started = *self.started_at_ms.lock().unwrap();
        let floor = if self.first_sync_done.load(Ordering::SeqCst) {
            now.saturating_sub(15 * 60_000)
        } else {
            started.saturating_sub(30_000)
        };
        if incoming.timestamp_ms < floor && incoming.kind != NotificationKind::Invite {
            return;
        }
        if incoming.network.is_none() {
            incoming.network = self.cached_bridge(room.room_id()).map(|b| b.network_name);
        }
        self.shared.router.submit(incoming);
    }

    pub(crate) async fn notification_from_raw(
        &self,
        room: &Room,
        raw: RawAnySyncOrStrippedTimelineEvent,
        highlight: bool,
        sound: bool,
    ) -> Option<IncomingNotification> {
        let room_name = room.display_name().await.map(|n| n.to_string()).unwrap_or_else(|_| room.room_id().to_string());
        let is_dm = room.is_direct().await.unwrap_or(false);
        let base = |event_id: String, sender: String, body: String, kind, ts| IncomingNotification {
            key: self.key(room.room_id()),
            event_id,
            sender,
            sender_name: None,
            sender_avatar: None,
            room_name: room_name.clone(),
            room_avatar: room.avatar_url().map(|u| u.to_string()),
            body,
            kind,
            is_dm,
            is_highlight: highlight,
            sound,
            timestamp_ms: ts,
            network: None,
        };
        let mut n = match raw {
            RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                let ev = raw.deserialize().ok()?;
                let ts = u64::from(ev.origin_server_ts().0);
                let (body, kind) = match &ev {
                    AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::CallInvite(_))
                    | AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::CallNotify(_))
                    | AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RtcNotification(_)) => {
                        ("📞 Incoming call".to_owned(), NotificationKind::Call)
                    }
                    AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::Reaction(r)) => {
                        let key = r.as_original().map(|o| o.content.relates_to.key.clone()).unwrap_or_default();
                        (format!("Reacted {key}"), NotificationKind::Reaction)
                    }
                    other => (rooms::preview_from_event(other)?.body, NotificationKind::Message),
                };
                base(ev.event_id().to_string(), ev.sender().to_string(), body, kind, ts)
            }
            RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => {
                let AnyStrippedStateEvent::RoomMember(m) = raw.deserialize().ok()? else { return None };
                let ev_id = format!("invite:{}:{}", room.room_id(), m.sender);
                base(ev_id, m.sender.to_string(), "invited you".into(), NotificationKind::Invite, now_ms())
            }
        };
        if let Ok(uid) = matrix_sdk::ruma::UserId::parse(&n.sender) {
            if let Ok(Some(member)) = room.get_member_no_sync(&uid).await {
                n.sender_name = member.display_name().map(ToOwned::to_owned);
                n.sender_avatar = member.avatar_url().map(|u| u.to_string());
            }
        }
        Some(n)
    }

    // ---- rooms → inbox ---------------------------------------------------------------------

    pub(crate) async fn spaces(&self) -> &SpaceService {
        self.spaces.get_or_init(|| SpaceService::new(self.client.clone())).await
    }

    fn cached_bridge(&self, room: &RoomId) -> Option<BridgeInfo> {
        self.bridges.lock().unwrap().rooms.get(room).cloned().flatten()
    }

    fn bridge_cache_path_for(shared: &Shared, id: &AccountId) -> std::path::PathBuf {
        shared.config.paths.account_store_dir(id).join("accord-bridges.json")
    }

    fn save_bridge_cache(&self) {
        let bytes = serde_json::to_vec(&*self.bridges.lock().unwrap()).unwrap_or_default();
        let _ = std::fs::write(Self::bridge_cache_path_for(&self.shared, &self.id), bytes);
    }

    /// Recompute one room's summary and push it into the inbox.
    pub(crate) async fn refresh_room(&self, room: &Room) {
        let room_id = room.room_id().to_owned();
        let mut bridge = rooms::local_bridge_info(room).await;
        if let Some(b) = &bridge {
            let mut cache = self.bridges.lock().unwrap();
            if cache.rooms.get(&room_id) != Some(&Some(b.clone())) {
                cache.rooms.insert(room_id.clone(), Some(b.clone()));
                drop(cache);
                self.save_bridge_cache();
            }
        } else {
            let cached = self.bridges.lock().unwrap().rooms.get(&room_id).cloned();
            match cached {
                Some(b) => bridge = b,
                None => self.queue_bridge_probe(&room_id, room),
            }
        }
        // Beeper's spaces are per-bridge-login containers (often named by a UUID), not
        // something people organise with; Beeper's own apps ignore them, and so does Accord.
        let parent_spaces = match self.spaces.get() {
            Some(s) if !self.is_beeper() => s.joined_parent_ids_of_child(&room_id).await,
            _ => Vec::new(),
        };
        let extras = SummaryExtras {
            preview: self.previews.lock().unwrap().get(&room_id).cloned(),
            bridge,
            parent_spaces,
            notification_mode: self.notification_modes.lock().unwrap().get(&room_id).copied(),
            beeper: self.is_beeper(),
        };
        let summary: RoomSummary = rooms::compute_summary(self.id, room, extras).await;
        // Named after a bare user ID: sliding sync only loads the members it needs, so this
        // small room hasn't got its people's names yet. Load its members once, then rename.
        if summary.name.starts_with('@') && summary.joined_members <= 20 && !room.are_members_synced() {
            if let Some(tx) = self.member_queue.lock().unwrap().as_ref() {
                let _ = tx.send(room_id.clone());
            }
        }
        self.shared.inbox.upsert(summary);
    }

    /// Loads queued rooms' member lists one at a time, then refreshes their summaries.
    fn spawn_member_loader(self: &Arc<Self>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<OwnedRoomId>();
        *self.member_queue.lock().unwrap() = Some(tx);
        let me = Arc::downgrade(self);
        self.spawn(async move {
            let mut done = HashSet::new();
            while let Some(room_id) = rx.recv().await {
                if !done.insert(room_id.clone()) {
                    continue;
                }
                let Some(me) = me.upgrade() else { return };
                if let Some(room) = me.client.get_room(&room_id) {
                    match room.sync_members().await {
                        Ok(()) => me.refresh_room(&room).await,
                        Err(e) => debug!(%room_id, "member load failed: {e}"),
                    }
                }
                drop(me);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }

    async fn refresh_notification_modes(&self) {
        let settings = self.client.notification_settings().await;
        let mut modes = HashMap::new();
        for room in self.client.rooms() {
            let mode = settings.get_user_defined_room_notification_mode(room.room_id()).await;
            if let Some(m) = mode {
                modes.insert(room.room_id().to_owned(), m.into());
            }
        }
        *self.notification_modes.lock().unwrap() = modes;
    }

    pub(crate) async fn refresh_all_rooms(&self) {
        let rooms = self.client.rooms();
        let current: HashSet<OwnedRoomId> = rooms.iter().map(|r| r.room_id().to_owned()).collect();
        for key in self
            .shared
            .inbox
            .snapshot(&crate::InboxFilter {
                accounts: Some(vec![self.id]),
                include_spaces: true,
                include_bridge_management: true,
                include_left: true,
                ..Default::default()
            })
            .into_iter()
            .map(|s| s.key)
        {
            if !current.contains(&key.room) {
                self.shared.inbox.remove(&key);
            }
        }
        for room in rooms {
            self.refresh_room(&room).await;
        }
    }

    fn spawn_room_watcher(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        let client = self.client.clone();
        self.spawn(async move {
            let mut notable = client.room_info_notable_update_receiver();
            let (_initial, rooms_stream) = client.rooms_stream();
            futures_util::pin_mut!(rooms_stream);
            let mut settings_changes = client.notification_settings().await.subscribe_to_changes();
            if let Some(me) = me.upgrade() {
                me.spaces().await;
                me.refresh_notification_modes().await;
                me.refresh_all_rooms().await;
            }
            // Room updates come in bursts; coalesce per 250 ms.
            let mut dirty: HashSet<OwnedRoomId> = HashSet::new();
            let mut full = false;
            let mut tick = tokio::time::interval(Duration::from_millis(250));
            loop {
                tokio::select! {
                    u = notable.recv() => match u {
                        Ok(u) => { dirty.insert(u.room_id); }
                        Err(RecvError::Lagged(_)) => full = true,
                        Err(RecvError::Closed) => return,
                    },
                    d = rooms_stream.next() => match d {
                        Some(_) => full = true,
                        None => return,
                    },
                    s = settings_changes.recv() => match s {
                        Ok(_) | Err(RecvError::Lagged(_)) => {
                            if let Some(me) = me.upgrade() { me.refresh_notification_modes().await; }
                            full = true;
                        }
                        Err(RecvError::Closed) => {}
                    },
                    _ = tick.tick() => {
                        let Some(me) = me.upgrade() else { return };
                        if full {
                            full = false;
                            dirty.clear();
                            me.spaces().await.top_level_joined_spaces().await;
                            me.refresh_all_rooms().await;
                        } else {
                            for id in dirty.drain() {
                                if let Some(room) = me.client.get_room(&id) {
                                    me.refresh_room(&room).await;
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    fn queue_bridge_probe(&self, room_id: &RoomId, room: &Room) {
        // Only worth a request when the room plausibly is bridged.
        let plausible = self.is_beeper() || room.joined_members_count() <= 50;
        if !plausible || room.state() != matrix_sdk::RoomState::Joined || room.is_space() {
            return;
        }
        if let Some(tx) = self.probe_queue.lock().unwrap().as_ref() {
            let _ = tx.send(room_id.to_owned());
        }
    }

    /// Sliding sync does not request `m.bridge` state (the required-state list in
    /// `matrix-sdk-ui` is fixed), so fetch it once per room, slowly, and cache the answer.
    fn spawn_bridge_prober(self: &Arc<Self>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<OwnedRoomId>();
        *self.probe_queue.lock().unwrap() = Some(tx);
        let me = Arc::downgrade(self);
        self.spawn(async move {
            let mut in_flight = HashSet::new();
            while let Some(room_id) = rx.recv().await {
                if !in_flight.insert(room_id.clone()) {
                    continue;
                }
                let Some(me) = me.upgrade() else { return };
                if me.bridges.lock().unwrap().rooms.contains_key(&room_id) {
                    continue;
                }
                let req = get_state_events::v3::Request::new(room_id.clone());
                let found = match me.client.send(req).await {
                    Ok(resp) => resp.room_state.iter().find_map(|raw| {
                        let v: serde_json::Value = serde_json::from_str(raw.json().get()).ok()?;
                        let ty = v.get("type")?.as_str()?;
                        if !bridge::BRIDGE_EVENT_TYPES.contains(&ty) {
                            return None;
                        }
                        bridge::parse_bridge_content(v.get("content")?)
                    }),
                    Err(e) => {
                        debug!(%room_id, "bridge probe failed: {e}");
                        continue;
                    }
                };
                me.bridges.lock().unwrap().rooms.insert(room_id.clone(), found);
                me.save_bridge_cache();
                if let Some(room) = me.client.get_room(&room_id) {
                    me.refresh_room(&room).await;
                }
                drop(me);
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        });
    }
}
