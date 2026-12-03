//! The main window: server rail (Home · pinned Beeper bridges · Matrix spaces), channel panel
//! with the Discord-style user panel and account switcher, conversation, and dialogs.

use std::{collections::HashSet, sync::Arc, time::Duration};

use accord_core::{
    AccountId, AccountKind, AccountManager, AccountState, AccountSummary, BackendEvent, InboxFilter, NetworkSummary,
    RoomKey, RoomSummary, SasEmoji, SpaceEntry, UnreadTotals, VerificationOutcome,
};
use futures::{
    channel::{mpsc, oneshot},
    StreamExt,
};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, FontWeight, SharedString, Subscription, Window};
use tokio::runtime::Handle;

use gpui_kit_material::{
    prelude::{
        Avatar, ButtonVariant, ConnectedButtonGroup, ExtendedFab, FabMenu, FabMenuItem, FabSize, GroupSelection,
        IconButton, ListDensity, ListItem, ListLeading, LoadingIndicator, MaterialButton, MaterialContextMenu,
        MaterialDialog, MaterialMenu, MaterialMenuItem, MaterialTooltip, MenuGroup, Snackbar, SnackbarDuration,
        TextField,
    },
    shapes::{MaterialShape, ShapeKind},
    tokens::shape::{list_corners, OuterCorners},
    tokens::typography::TypeRole,
};

use crate::{
    avatars::{avatar_or_image, AvatarStore},
    bridge::on_backend,
    chat::{ChatEvent, ChatView},
    create::{CreateEvent, CreateView},
    info::{InfoEvent, RoomInfoView},
    login::{LoginEvent, LoginView},
    settings::{SettingsEvent, SettingsView},
    theme::*,
};

#[derive(Debug, Clone, PartialEq)]
enum Server {
    Home,
    Bridge(String),
    Space(RoomKey),
}

/// One entry of the (virtualised) room list.
#[derive(Clone, PartialEq)]
enum PanelItem {
    Label(String),
    /// Index into `rooms`; the key guards against reordering.
    Invite(usize, RoomKey, OuterCorners),
    Room(usize, RoomKey, OuterCorners, bool),
    /// Index into the space's `space_children`.
    Child(usize, RoomKey, OuterCorners),
    Bottom,
}

/// Mobile long-press bottom drawer for rail icons (Home, bridges, spaces) and room/channel rows.
enum AppSheet {
    Home,
    Bridge(NetworkSummary),
    Space(SpaceEntry),
    Room(RoomSummary),
}

/// An incoming call, ringing.
struct Ringing {
    room: RoomKey,
    caller: String,
    room_name: String,
    video: bool,
    /// Legacy 1:1 calls can be declined.
    call_id: Option<String>,
    since: std::time::Instant,
}

/// Which panel is active in Lampcord-style 3-panel mobile navigation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MobilePanel {
    /// Server / channel list (left panel).
    Start,
    /// Active conversation (center panel).
    Center,
    /// Room info or thread (right panel).
    End,
}

/// 2nd-order damped harmonic oscillator spring matching Compose's `spring(dampingRatio, stiffness)`.
#[derive(Clone, Copy, Debug)]
struct SpringAnim {
    value: f32,
    velocity: f32,
    target: f32,
    damping: f32,
    stiffness: f32,
    last_tick: Option<std::time::Instant>,
}

impl SpringAnim {
    fn new(initial: f32, damping: f32, stiffness: f32) -> Self {
        Self { value: initial, velocity: 0.0, target: initial, damping, stiffness, last_tick: None }
    }

    fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
        self.last_tick = None;
    }

    fn set_target(&mut self, target: f32) {
        if (self.target - target).abs() > 0.0001 || (self.value - target).abs() > 0.0001 {
            self.target = target;
            if self.last_tick.is_none() {
                self.last_tick = Some(std::time::Instant::now());
            }
        }
    }

    /// Advance the spring to `now`. Returns `true` while still moving (caller should request next frame).
    fn step(&mut self, eps_val: f32, eps_vel: f32) -> bool {
        let Some(prev) = self.last_tick else {
            return false;
        };
        let now = std::time::Instant::now();
        let total_dt = now.duration_since(prev).as_secs_f32().min(0.05);
        self.last_tick = Some(now);
        if total_dt <= 0.0 {
            return true;
        }
        let c = 2.0 * self.damping * self.stiffness.sqrt();
        let steps = ((total_dt * 240.0).ceil() as u32).clamp(1, 16);
        let dt = total_dt / steps as f32;
        for _ in 0..steps {
            let a = -self.stiffness * (self.value - self.target) - c * self.velocity;
            self.velocity += a * dt;
            self.value += self.velocity * dt;
        }
        if (self.value - self.target).abs() < eps_val && self.velocity.abs() < eps_vel {
            self.value = self.target;
            self.velocity = 0.0;
            self.last_tick = None;
            false
        } else {
            true
        }
    }
}

enum VerifyStage {
    /// Another device (or user) asked to verify with this device.
    Incoming { other_user: Option<String> },
    /// Waiting for the other device or user to accept our request.
    Waiting,
    /// Accepted; starting the verification check.
    Starting,
    /// Waiting, with a QR code the other device can scan.
    Qr(Vec<u8>),
    /// The other device scanned our code; does it say so?
    Scanned,
    /// The other device shows a code: scan it (or compare emojis).
    ScanOffer,
    Compare(Vec<SasEmoji>),
    Finished(String),
}

struct VerifyPrompt {
    label: String,
    stage: VerifyStage,
    answer: Option<oneshot::Sender<bool>>,
    /// Switches from the QR code to comparing emojis.
    want_sas: Option<oneshot::Sender<()>>,
    /// Cancels the in-flight verification request.
    cancel: Option<oneshot::Sender<()>>,
    /// The other device shows a code we can scan: scanned codes go here.
    scan: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

/// What a scanned QR code is for.
enum ScanTarget {
    /// Device verification: the code goes to the verification flow.
    Verify(mpsc::UnboundedSender<Vec<u8>>),
    /// Signing in this device with a code a signed-in device shows (MSC4108).
    Login(gpui::WeakEntity<LoginView>),
    /// Signing in a new device for this account by scanning its code (MSC4108).
    LinkDevice(AccountId),
}

/// The camera QR scanner (Android): its viewfinder and whether a frame is being decoded.
struct Scanner {
    camera: crate::qr_scan::Camera,
    seen: u64,
    image: Option<Arc<gpui::RenderImage>>,
    decoding: bool,
    target: ScanTarget,
    error: Option<String>,
}

enum VerifyMsg {
    Incoming { label: String, other_user: Option<String>, accept: oneshot::Sender<bool> },
    Stage(String, VerifyStage, Option<oneshot::Sender<()>>),
    Ask(Vec<SasEmoji>, oneshot::Sender<bool>),
    Qr(Vec<u8>, oneshot::Sender<()>),
    Scanned(oneshot::Sender<bool>),
    /// We can scan the other device's code (and, if no QR is shown, switch to emojis).
    OfferScan(mpsc::UnboundedSender<Vec<u8>>, Option<oneshot::Sender<()>>),
    Dismiss,
}

pub struct AppView {
    /// Room, space and user pictures, shared with the conversation view.
    avatars: Entity<AvatarStore>,
    mgr: Arc<AccountManager>,
    rt: Handle,
    server: Server,
    rail_filter: Option<AccountId>,
    room: Option<RoomKey>,
    accounts: Vec<AccountSummary>,
    bridges: Vec<NetworkSummary>,
    spaces: Vec<SpaceEntry>,
    rooms: Vec<RoomSummary>,
    totals: UnreadTotals,
    chat: Option<Entity<ChatView>>,
    switcher_open: bool,
    /// The rail item under the pointer (drives its hover pill and shape).
    rail_hover: Option<SharedString>,
    /// The room row under the pointer (its hover layer fades in).
    room_hover: Option<RoomKey>,
    panel_hover: bool,
    /// Room waiting for the leave confirmation.
    confirm_leave: Option<RoomSummary>,
    /// Mobile long-press bottom drawer for spaces and rooms/channels.
    app_sheet: Option<(AppSheet, std::time::Instant)>,
    /// When the bottom drawer was dismissed (it slides away before it is dropped).
    app_sheet_closing: Option<std::time::Instant>,
    filter: RoomFilter,
    /// The room list's filter menu is open.
    filter_open: bool,
    /// The window's root focus, so app-wide shortcuts (Ctrl+K) reach this view.
    focus: gpui::FocusHandle,
    /// Ctrl+K quick switcher: its search field and highlighted result.
    quick: Option<(Entity<gpui_kit::component::input::InputState>, Subscription)>,
    quick_sel: usize,
    /// When set, the quick switcher picks rooms to add to this space instead of opening them.
    quick_target: Option<RoomKey>,
    /// When set, the quick switcher picks where to forward this message.
    quick_forward: Option<accord_core::matrix_sdk::ruma::events::room::message::RoomMessageEventContent>,
    /// When set, the quick switcher picks where to send what another app shared.
    quick_share: Option<crate::os::SharePayload>,
    chat_sub: Option<Subscription>,
    /// A thread open beside the conversation.
    thread: Option<(Entity<ChatView>, Subscription)>,
    /// The room whose info panel is open.
    info: Option<(Entity<RoomInfoView>, Subscription)>,
    /// The side panels as last shown, kept while they slide out after closing.
    info_last: Option<Entity<RoomInfoView>>,
    thread_last: Option<Entity<ChatView>>,
    settings: Option<(Entity<SettingsView>, Subscription)>,
    /// Beeper bridge states by protocol.
    bridge_states: std::collections::HashMap<String, accord_core::BridgeStatus>,
    space_children: std::collections::HashMap<RoomKey, Vec<SpaceEntry>>,
    /// Bumped on every rail selection, so the panel's content plays its entrance.
    nav_gen: u64,
    /// The room list: measured rows, only the visible ones built.
    panel_list: gpui::ListState,
    panel_items: Vec<PanelItem>,
    panel_gen: u64,
    login: Option<(Entity<LoginView>, Subscription)>,
    create: Option<(Entity<CreateView>, Subscription)>,
    verify: Option<VerifyPrompt>,
    verify_open: bool,
    /// Dialogs playing their close motion; dropped once it has finished.
    closing: Vec<gpui::AnyView>,
    verify_tx: mpsc::UnboundedSender<VerifyMsg>,
    seen_flows: HashSet<String>,
    toast: Option<String>,
    /// Someone calling, while it rings.
    ringing: Option<Ringing>,
    /// Active in-app call (shown in the floating minimized call bar).
    active_call: Option<crate::os::ActiveCall>,
    /// Asking for who to chat with (or search for) on a network: protocol, search?, field.
    bridge_prompt: Option<(String, bool, Entity<gpui_kit::component::input::InputState>)>,
    /// "Set status" dialog from the user panel: the account and the message being typed.
    status_prompt: Option<(AccountId, Entity<gpui_kit::component::input::InputState>)>,
    /// App lock: whether the lock screen is up, its PIN field and error, and when the window
    /// last went to the background.
    /// The camera QR scanner, while open.
    scanner: Option<Scanner>,
    /// Linking a new device (MSC4108): what to show while it runs.
    link: Option<accord_core::LinkDeviceStep>,
    /// A widget asking for access, waiting for Allow / Deny.
    cap_request: Option<crate::os::CapabilityRequest>,
    locked: bool,
    lock_pin: Entity<gpui_kit::component::input::InputState>,
    lock_error: Option<String>,
    hidden_since: Option<std::time::Instant>,
    /// Each account's custom status message (fetched once, updated when you change it).
    own_status: std::collections::HashMap<AccountId, Option<String>>,
    pending_open: Option<RoomKey>,
    /// Active panel in mobile 3-panel layout (Start = list, Center = chat, End = room info/thread).
    mobile_panel: MobilePanel,
    /// Expressive spring driving the horizontal panel offset (Lampcord: damping=0.85, stiffness=1200).
    panel_spring: SpringAnim,
    /// Whether the user is actively dragging the 3-panel container, and the offset when drag started.
    panel_dragging: bool,
    panel_drag_base: f32,
    /// Vertical spring for fullscreen mobile Settings (Lampcord Phoenix: damping=0.78, stiffness=300).
    /// `0.0` = fully open, `1.0` = offscreen bottom.
    settings_spring: SpringAnim,
    settings_closing: bool,
    /// When the desktop Settings dialog started fading out (it is dropped once it has gone).
    settings_fade: Option<std::time::Instant>,
    /// Live Android predictive back gesture progress (0.0..=1.0) and edge (0=left, 1=right).
    back_progress: f32,
    back_edge: i32,
    /// Live horizontal drag offset while swiping Settings (dp).
    swipe_dx: f32,
    /// Pending startup restore of the last open space/bridge and room (cleared once restored or on manual nav).
    restore_server: Option<Server>,
    restore_room: Option<RoomKey>,
    demo: bool,
}

impl AppView {
    pub fn new(mgr: Arc<AccountManager>, rt: Handle, demo: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // Inbox changes → re-read (coalesced to ~10 fps) and attempt pending startup restore.
        let mut sub = mgr.inbox().subscribe();
        cx.spawn_in(window, async move |this, cx| {
            while sub.next().await.is_some() {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                if this
                    .update_in(cx, |t, window, cx| {
                        t.refresh(cx);
                        t.try_restore(window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Due reminders: mark the chat unread and notify.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(20)).await;
            let alive = this
                .update(cx, |t, cx| {
                    let due = cx.global_mut::<crate::reminders::Reminders>().take_due(crate::reminders::now_ms());
                    for r in due {
                        run_room_action(&t.mgr, &t.rt, r.key.clone(), RoomAction::MarkUnread);
                        t.mgr.notifications().submit(accord_core::IncomingNotification {
                            key: r.key.clone(),
                            event_id: format!("reminder-{}", r.at_ms),
                            sender: String::new(),
                            sender_name: Some("Reminder".into()),
                            sender_avatar: None,
                            room_name: r.room_name.clone(),
                            room_avatar: None,
                            body: format!("You asked to be reminded about {}", r.room_name),
                            kind: accord_core::NotificationKind::Message,
                            is_dm: false,
                            is_highlight: true,
                            sound: true,
                            timestamp_ms: r.at_ms,
                            network: None,
                        });
                        t.toast = Some(format!("Reminder: {}", r.room_name));
                    }
                    cx.notify();
                })
                .is_ok();
            if !alive {
                break;
            }
        })
        .detach();

        // Phones: Escape (older Android back button / hardware Escape) steps back a pane, unless
        // the conversation has something of its own to close first.
        let weak = cx.entity().downgrade();
        cx.intercept_keystrokes(move |ev, window, cx| {
            if ev.keystroke.key != "escape" || !crate::theme::is_compact(window) {
                return;
            }
            let compact = crate::theme::is_compact(window);
            let _ = weak.update(cx, |this, cx| {
                // Settings sits above everything else: always let Escape/Back step back inside it.
                if this.settings.is_some() {
                    if this.go_back(compact, window, cx) {
                        cx.stop_propagation();
                    }
                    return;
                }
                let busy = this.chat.as_ref().is_some_and(|c| c.read(cx).has_transient())
                    || this.thread.as_ref().is_some_and(|(t, _)| t.read(cx).has_transient())
                    || this.quick.is_some()
                    || this.login.is_some()
                    || this.create.is_some();
                if !busy && this.go_back(compact, window, cx) {
                    cx.stop_propagation();
                }
            });
        })
        .detach();

        // App lock: biometric results, Enter in the PIN field, and locking after the timeout.
        let mut unlock_rx = crate::os::subscribe_unlocks();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(ok) = unlock_rx.next().await {
                let alive = this.update_in(cx, |t, window, cx| {
                    if ok {
                        t.unlock(window, cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                let away = this.hidden_since.take().map(|t| t.elapsed()).unwrap_or_default();
                let p = crate::prefs::Prefs::get(cx);
                // `away` is zero on the very first activation (nothing to re-lock yet).
                if !this.locked && away > Duration::ZERO && crate::applock::should_lock(p.app_lock, p.lock_timeout_secs, away)
                {
                    this.lock(window, cx);
                }
            } else if this.hidden_since.is_none() {
                this.hidden_since = Some(std::time::Instant::now());
            }
        })
        .detach();

        // Widgets asking for access to the room.
        let mut cap_rx = crate::os::subscribe_capability_requests();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(req) = cap_rx.next().await {
                let alive = this.update(cx, |t, cx| {
                    if let Some(old) = t.cap_request.replace(req) {
                        let _ = old.answer.send(false);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Active in-app call state: drives the floating minimized call bar.
        let mut call_rx = crate::os::subscribe_active_call();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(call) = call_rx.next().await {
                let alive = this.update(cx, |t, cx| {
                    t.active_call = call;
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Network changes (Android's monitor): redraw the offline banner and queued messages.
        let mut net_rx = crate::os::subscribe_network();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(online) = net_rx.next().await {
                let alive = this.update(cx, |t, cx| {
                    if online {
                        let mgr = t.mgr.clone();
                        t.rt.spawn(async move { mgr.resume_send_queues().await });
                    }
                    if let Some(chat) = &t.chat {
                        chat.update(cx, |_, cx| cx.notify());
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Photos and videos from the camera or photo picker (Android): the open conversation's
        // pre-send preview.
        let mut media_rx = crate::os::subscribe_media();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(paths) = media_rx.next().await {
                let alive = this.update(cx, |t, cx| match &t.chat {
                    Some(chat) => chat.update(cx, |c, cx| c.stage_files(paths, cx)),
                    None => {
                        t.toast = Some("Open a conversation to send these".into());
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // matrix: / matrix.to links opened from other apps or the command line.
        let mut link_rx = crate::os::subscribe_links();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(link) = link_rx.next().await {
                let alive = this.update_in(cx, |t, window, cx| t.open_matrix_link(link, window, cx));
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Text and files shared from other apps (Android share sheet): pick a conversation.
        let mut share_rx = crate::os::subscribe_shares();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(p) = share_rx.next().await {
                let alive = this.update_in(cx, |t, window, cx| {
                    t.quick_share = Some(p);
                    t.open_quick(window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Android 13+/14+ predictive back gesture stream (coalesced to 1 UI update per frame).
        let mut back_rx = crate::os::subscribe_back();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(mut ev) = back_rx.next().await {
                while let Ok(next) = back_rx.try_recv() {
                    let terminal = matches!(next.phase, crate::os::BackPhase::Invoked | crate::os::BackPhase::Cancelled);
                    ev = next;
                    if terminal {
                        break;
                    }
                }
                let alive = this.update_in(cx, |t, window, cx| {
                    let compact = crate::theme::is_compact(window);
                    match ev.phase {
                        crate::os::BackPhase::Started | crate::os::BackPhase::Progressed => {
                            t.back_progress = ev.progress;
                            t.back_edge = ev.edge;
                            cx.notify();
                        }
                        crate::os::BackPhase::Cancelled => {
                            t.back_progress = 0.0;
                            cx.notify();
                        }
                        crate::os::BackPhase::Invoked => {
                            t.back_progress = 0.0;
                            t.go_back(compact, window, cx);
                        }
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Android horizontal swipe gestures (coalesced so high-rate touch never queues frames).
        let mut swipe_rx = crate::os::subscribe_swipe();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(mut ev) = swipe_rx.next().await {
                while let Ok(next) = swipe_rx.try_recv() {
                    let terminal = matches!(next.phase, crate::os::SwipePhase::Ended | crate::os::SwipePhase::Cancelled);
                    ev = next;
                    if terminal {
                        break;
                    }
                }
                let alive = this.update_in(cx, |t, window, cx| {
                    t.handle_horizontal_swipe(ev, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Hidden online status: tell each server once its account is up.
        if !demo && !crate::prefs::Prefs::get(cx).share_presence {
            for a in mgr.accounts() {
                rt.spawn(async move {
                    if a.wait_ready(Duration::from_secs(120)).await.is_ok() {
                        let _ = a.set_presence(false).await;
                    }
                });
            }
        }

        // Backend events.
        let mut events = mgr.subscribe();
        cx.spawn_in(window, async move |this, cx| loop {
            match events.recv().await {
                Ok(e) => {
                    // A clicked notification brings the window forward (from the tray too).
                    let raise = matches!(e, BackendEvent::OpenRoom(_));
                    let res = this.update_in(cx, |t, window, cx| {
                        if raise {
                            window.activate_window();
                        }
                        t.on_event(e, cx)
                    });
                    if res.is_err() {
                        break;
                    }
                }
                // Events were dropped: catch up on everything rather than miss a change.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if this.update(cx, |t, cx| t.refresh(cx)).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        })
        .detach();

        // Spaces need async work in the SDK; refresh them periodically.
        cx.spawn(async move |this, cx| loop {
            let Ok(Some(task)) = this.update(cx, |t, _| {
                let mgr = t.mgr.clone();
                Some(on_backend(&t.rt, async move { mgr.all_spaces().await }))
            }) else {
                break;
            };
            if let Some(spaces) = task.await {
                if this
                    .update(cx, |t, cx| {
                        t.spaces = spaces;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
            cx.background_executor().timer(Duration::from_secs(15)).await;
        })
        .detach();

        // Beeper bridge connection states, every minute.
        cx.spawn(async move |this, cx| loop {
            let Ok(task) = this.update(cx, |t, _| {
                let mgr = t.mgr.clone();
                on_backend(&t.rt, async move {
                    let mut out = Vec::new();
                    for a in mgr.accounts() {
                        if a.is_beeper() {
                            if let Ok(states) = a.bridge_states().await {
                                out.extend(states);
                            }
                        }
                    }
                    out
                })
            }) else {
                break;
            };
            if let Some(states) = task.await {
                if this
                    .update(cx, |t, cx| {
                        t.bridge_states = states.into_iter().map(|s| (s.protocol.clone(), s)).collect();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
            cx.background_executor().timer(Duration::from_secs(60)).await;
        })
        .detach();

        // Back in front (phones unfreeze us; desktops after sleep): sync right away rather than
        // after a retry's wait.
        cx.observe_window_activation(window, |this, window, _| {
            if window.is_window_active() {
                let mgr = this.mgr.clone();
                this.rt.spawn(async move { mgr.wake_sync().await });
            }
        })
        .detach();

        // Verification prompts from backend tasks.
        let (verify_tx, mut verify_rx) = mpsc::unbounded::<VerifyMsg>();
        cx.spawn(async move |this, cx| {
            while let Some(m) = verify_rx.next().await {
                if this
                    .update(cx, |t, cx| {
                        match m {
                            VerifyMsg::Incoming { label, other_user, accept } => {
                                crate::os::keep_alive(true);
                                t.verify = Some(VerifyPrompt {
                                    label,
                                    stage: VerifyStage::Incoming { other_user },
                                    answer: Some(accept),
                                    want_sas: None,
                                    cancel: None,
                                    scan: None,
                                });
                                t.verify_open = true;
                            }
                            VerifyMsg::Stage(label, stage, cancel) => {
                                // Phones: stay alive while switching to the other app to verify.
                                crate::os::keep_alive(!matches!(stage, VerifyStage::Finished(_)));
                                t.verify = Some(VerifyPrompt { label, stage, answer: None, want_sas: None, cancel, scan: None });
                                t.verify_open = true;
                            }
                            VerifyMsg::Ask(emojis, tx) => {
                                let (label, cancel) = match t.verify.as_mut() {
                                    Some(v) => (v.label.clone(), v.cancel.take()),
                                    None => (String::new(), None),
                                };
                                t.verify = Some(VerifyPrompt {
                                    label,
                                    stage: VerifyStage::Compare(emojis),
                                    answer: Some(tx),
                                    want_sas: None,
                                    cancel,
                                    scan: None,
                                });
                                t.verify_open = true;
                            }
                            VerifyMsg::Qr(bytes, sas) => {
                                let (label, cancel, scan) = match t.verify.as_mut() {
                                    Some(v) => (v.label.clone(), v.cancel.take(), v.scan.take()),
                                    None => (String::new(), None, None),
                                };
                                t.verify = Some(VerifyPrompt {
                                    label,
                                    stage: VerifyStage::Qr(bytes),
                                    answer: None,
                                    want_sas: Some(sas),
                                    cancel,
                                    scan,
                                });
                                t.verify_open = true;
                            }
                            VerifyMsg::OfferScan(codes, sas) => {
                                if let Some(v) = t.verify.as_mut() {
                                    v.scan = Some(codes);
                                    if v.want_sas.is_none() {
                                        v.want_sas = sas;
                                    }
                                    if matches!(v.stage, VerifyStage::Starting | VerifyStage::Waiting) {
                                        v.stage = VerifyStage::ScanOffer;
                                    }
                                }
                                t.verify_open = true;
                            }
                            VerifyMsg::Scanned(tx) => {
                                let (label, cancel) = match t.verify.as_mut() {
                                    Some(v) => (v.label.clone(), v.cancel.take()),
                                    None => (String::new(), None),
                                };
                                t.verify = Some(VerifyPrompt {
                                    label,
                                    stage: VerifyStage::Scanned,
                                    answer: Some(tx),
                                    want_sas: None,
                                    cancel,
                                    scan: None,
                                });
                                t.verify_open = true;
                            }
                            VerifyMsg::Dismiss => {
                                crate::os::keep_alive(false);
                                t.close_verify(cx);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Closing the window: hide to the tray (app keeps running under QuitMode::Explicit)
        // or quit, as Settings › Application says.
        #[cfg(all(target_os = "linux", not(target_os = "android")))]
        window.on_window_should_close(cx, |_window, cx| {
            let close_to_tray = cx.global::<crate::prefs::Prefs>().close_to_tray
                && cx.try_global::<crate::TrayActive>().is_some_and(|t| t.0);
            if !close_to_tray {
                cx.quit();
            }
            true
        });

        let avatars = cx.new(|_| AvatarStore::new(mgr.clone(), rt.clone()));
        cx.observe(&avatars, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            avatars,
            mgr,
            rt,
            server: Server::Home,
            rail_filter: None,
            room: None,
            accounts: vec![],
            bridges: vec![],
            spaces: vec![],
            rooms: vec![],
            totals: UnreadTotals::default(),
            chat: None,
            switcher_open: false,
            rail_hover: None,
            room_hover: None,
            panel_hover: false,
            confirm_leave: None,
            app_sheet: None,
            app_sheet_closing: None,
            filter: RoomFilter::All,
            filter_open: false,
            focus,
            quick: None,
            quick_sel: 0,
            quick_target: None,
            quick_forward: None,
            quick_share: None,
            chat_sub: None,
            thread: None,
            info: None,
            settings: None,
            bridge_states: Default::default(),
            space_children: Default::default(),
            nav_gen: 0,
            panel_list: gpui::ListState::new(0, gpui::ListAlignment::Top, px(400.)),
            panel_items: Vec::new(),
            panel_gen: 0,
            login: None,
            create: None,
            verify: None,
            verify_open: false,
            info_last: None,
            thread_last: None,
            closing: Vec::new(),
            verify_tx,
            seen_flows: HashSet::new(),
            toast: None,
            ringing: None,
            active_call: None,
            bridge_prompt: None,
            status_prompt: None,
            scanner: None,
            link: None,
            cap_request: None,
            locked: false,
            lock_pin: cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx).masked(true)),
            lock_error: None,
            hidden_since: None,
            own_status: Default::default(),
            pending_open: None,
            mobile_panel: MobilePanel::Start,
            panel_spring: SpringAnim::new(0.0, 0.85, 1200.0),
            panel_dragging: false,
            panel_drag_base: 0.0,
            settings_spring: SpringAnim::new(1.0, 0.78, 300.0),
            settings_closing: false,
            settings_fade: None,
            back_progress: 0.0,
            back_edge: 0,
            swipe_dx: 0.0,
            restore_server: if demo {
                None
            } else {
                crate::prefs::Prefs::get(cx).last_server.as_deref().and_then(decode_server)
            },
            restore_room: if demo {
                None
            } else {
                crate::prefs::Prefs::get(cx).last_room.as_deref().and_then(decode_room_key)
            },
            demo,
        };
        this.refresh(cx);
        this.try_restore(window, cx);
        // Enter in the lock screen's PIN field unlocks.
        cx.subscribe_in(&this.lock_pin, window, |this, _, ev: &gpui_kit::component::input::InputEvent, window, cx| {
            if matches!(ev, gpui_kit::component::input::InputEvent::PressEnter { .. }) {
                this.try_pin(window, cx);
            }
        })
        .detach();
        if crate::prefs::Prefs::get(cx).app_lock && !demo {
            this.lock(window, cx);
        }
        this
    }

    /// No network (Android's monitor), or every signed-in account has lost its connection.
    fn is_offline(&self) -> bool {
        if self.demo {
            return false;
        }
        if !crate::os::network_online() {
            return true;
        }
        let active: Vec<&AccountSummary> =
            self.accounts.iter().filter(|a| !matches!(a.state, AccountState::Disabled | AccountState::NeedsReauth { .. })).collect();
        !active.is_empty() && active.iter().all(|a| matches!(a.state, AccountState::Offline))
    }

    // ---- QR scanner ---------------------------------------------------------------------------

    fn scan_for_verification(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(codes) = self.verify.as_ref().and_then(|v| v.scan.clone()) else { return };
        self.open_scanner(ScanTarget::Verify(codes), window, cx);
    }

    fn open_scanner(&mut self, target: ScanTarget, window: &mut Window, cx: &mut Context<Self>) {
        match crate::qr_scan::Camera::start() {
            Ok(Some(camera)) => {
                self.scanner =
                    Some(Scanner { camera, seen: 0, image: None, decoding: false, target, error: None });
                window.request_animation_frame();
            }
            Ok(None) => self.toast = Some("Allow camera access, then try again".into()),
            Err(e) => self.toast = Some(e),
        }
        cx.notify();
    }

    /// Grant a new device access to `account` from its scanned code, showing the check code
    /// and opening the approval page as the flow asks.
    fn link_new_device(&mut self, account: AccountId, code: Vec<u8>, cx: &mut Context<Self>) {
        let (steps_tx, mut steps_rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move { mgr.account(&account)?.link_new_device(&code, steps_tx).await });
        cx.spawn(async move |this, cx| {
            while let Some(step) = steps_rx.recv().await {
                if let accord_core::LinkDeviceStep::Approve(url) = &step {
                    crate::os::open_url(url);
                }
                if this.update(cx, |t, cx| {
                    t.link = Some(step);
                    cx.notify();
                })
                .is_err()
                {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |t, cx| {
                t.link = None;
                t.toast = Some(match res {
                    Some(Ok(())) => "Your new device is signed in and verified".into(),
                    Some(Err(e)) => format!("Couldn't link the device: {e}"),
                    None => "Couldn't link the device".into(),
                });
                cx.notify();
            });
        })
        .detach();
        self.link = Some(accord_core::LinkDeviceStep::Finishing);
        cx.notify();
    }

    fn answer_capabilities(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(req) = self.cap_request.take() {
            let _ = req.answer.send(allow);
        }
        cx.notify();
    }

    fn render_capabilities(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let req = self.cap_request.as_ref()?;
        let list = div().id("cap-list").max_h(px(280.)).overflow_y_scroll().flex().flex_col().gap(px(4.)).children(
            req.capabilities.iter().map(|c| {
                typo(div().flex().gap(px(8.)).items_start(), TypeRole::BodySmall)
                    .child(icon("check_small", 16., ON_VAR))
                    .child(div().flex_1().min_w(px(0.)).child(c.clone()))
            }),
        );
        Some(
            MaterialDialog::new("widget-capabilities")
                .modal(true)
                .width(480.)
                .icon(sym("widgets"))
                .headline(format!("Allow {} to…", req.widget))
                .supporting_text(tr("This widget wants access to the room through your account."))
                .content(div().px(px(24.)).child(list))
                .action(MaterialButton::new("cap-deny").variant(ButtonVariant::Text).child(tr("Deny")).on_click(
                    cx.listener(|this, _, _, cx| this.answer_capabilities(false, cx)),
                ))
                .action(MaterialButton::new("cap-allow").variant(ButtonVariant::Filled).child(tr("Allow")).on_click(
                    cx.listener(|this, _, _, cx| this.answer_capabilities(true, cx)),
                ))
                .into_any_element(),
        )
    }

    fn render_link(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use accord_core::LinkDeviceStep;
        let step = self.link.as_ref()?;
        let (text, big): (String, Option<String>) = match step {
            LinkDeviceStep::ShowCheckCode(c) => ("Type this code on your new device:".into(), Some(format!("{c:02}"))),
            LinkDeviceStep::Approve(_) => ("Approve the new sign-in on the page that opened in your browser.".into(), None),
            LinkDeviceStep::Finishing => ("Connecting to your new device…".into(), None),
        };
        Some(
            MaterialDialog::new("link-device")
                .modal(true)
                .width(420.)
                .icon(sym("devices"))
                .headline(tr("Link new device"))
                .supporting_text(text)
                .content(div().px(px(24.)).flex().justify_center().children(
                    big.map(|b| typo(div(), TypeRole::DisplayMedium).child(b)),
                ))
                .action(MaterialButton::new("link-hide").variant(ButtonVariant::Text).child(tr("Hide")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.link = None;
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        )
    }

    fn close_scanner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.scanner.take() {
            if let Some(img) = s.image {
                let _ = window.drop_image(img);
            }
        }
        cx.notify();
    }

    /// A code was read: hand it to whoever asked.
    fn scanned(&mut self, code: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.scanner.as_ref() else { return };
        match &s.target {
            ScanTarget::Verify(tx) => {
                let _ = tx.unbounded_send(code);
                if let Some(v) = &mut self.verify {
                    v.stage = VerifyStage::Starting;
                }
            }
            ScanTarget::Login(login) => {
                let _ = login.update(cx, |l, cx| l.scanned_qr(code, cx));
            }
            ScanTarget::LinkDevice(account) => {
                let account = *account;
                self.link_new_device(account, code, cx);
            }
        }
        self.close_scanner(window, cx);
    }

    fn render_scanner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.scanner.as_mut()?;
        if let Some(e) = s.camera.error() {
            s.error = Some(e);
        }
        if let Some(frame) = s.camera.frame_since(s.seen) {
            s.seen = frame.number;
            // Viewfinder: the greyscale frame, upright.
            if let Some((w, h, px)) = crate::qr_scan::luma_to_bgra(frame.width, frame.height, &frame.luma, frame.rotation) {
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, px) {
                    let new = Arc::new(gpui::RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]));
                    if let Some(old) = s.image.replace(new) {
                        let _ = window.drop_image(old);
                    }
                }
            }
            // One decode at a time, off the UI thread.
            if !s.decoding {
                s.decoding = true;
                let task = cx
                    .background_executor()
                    .spawn(async move { crate::qr_scan::decode(frame.width, frame.height, &frame.luma) });
                cx.spawn_in(window, async move |this, cx| {
                    let code = task.await;
                    let _ = this.update_in(cx, |t, window, cx| {
                        if let Some(s) = t.scanner.as_mut() {
                            s.decoding = false;
                        }
                        if let Some(code) = code {
                            t.scanned(code, window, cx);
                        }
                    });
                })
                .detach();
            }
        }
        window.request_animation_frame();
        let s = self.scanner.as_ref()?;
        let view: AnyElement = match (&s.image, &s.error) {
            (_, Some(e)) => typo(div().text_color(gpui::white()), TypeRole::BodyLarge).child(e.clone()).into_any_element(),
            (Some(img), None) => gpui::img(gpui::ImageSource::Render(img.clone()))
                .max_w_full()
                .max_h(gpui::relative(0.7))
                .object_fit(gpui::ObjectFit::Contain)
                .into_any_element(),
            (None, None) => LoadingIndicator::new("scanner-loading", "Starting the camera").into_any_element(),
        };
        Some(
            gpui::deferred(enter_overlay(
                div()
                    .id("qr-scanner")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(gpui::black())
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(16.))
                    .p(px(24.))
                    .child(typo(div().text_color(gpui::white()), TypeRole::TitleMedium).child(tr("Point the camera at the QR code")))
                    .child(view)
                    .child(
                        MaterialButton::new("scanner-cancel")
                            .variant(ButtonVariant::Tonal)
                            .child(tr("Cancel"))
                            .on_click(cx.listener(|this, _, window, cx| this.close_scanner(window, cx))),
                    ),
                "qr-scanner-in",
                0.,
            ))
            .with_priority(90)
            .into_any_element(),
        )
    }

    // ---- app lock ---------------------------------------------------------------------------

    /// Show the lock screen (if a PIN is set) and offer biometrics.
    fn lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::applock::has_pin(self.mgr.config().secrets.as_ref()) {
            return;
        }
        self.locked = true;
        self.lock_error = None;
        self.lock_pin.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        if crate::prefs::Prefs::get(cx).lock_biometric {
            crate::os::request_biometric_unlock();
        }
        cx.notify();
    }

    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.locked = false;
        self.lock_error = None;
        // The biometric prompt itself pauses the activity; that doesn't count as leaving.
        self.hidden_since = None;
        self.lock_pin.update(cx, |s, cx| s.set_value("", window, cx));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn try_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.locked {
            return;
        }
        let pin = self.lock_pin.read(cx).value().trim().to_owned();
        if crate::applock::verify(self.mgr.config().secrets.as_ref(), &pin) {
            self.unlock(window, cx);
        } else {
            self.lock_error = Some(tr("Wrong PIN").to_string());
            self.lock_pin.update(cx, |s, cx| s.set_value("", window, cx));
            cx.notify();
        }
    }

    fn render_lock(&self, cx: &mut Context<Self>) -> AnyElement {
        let biometric = crate::prefs::Prefs::get(cx).lock_biometric && crate::os::biometrics_available();
        gpui::deferred(
            div()
                .id("app-lock")
                .absolute()
                .inset_0()
                .occlude()
                .bg(c(ColorRole::SURFACE))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(16.))
                .p(px(24.))
                .child(icon("lock", 48., PRIMARY))
                .child(typo(div(), TypeRole::HeadlineSmall).child(tr("Accord is locked")))
                .child(
                    typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(tr("Enter your PIN to continue")),
                )
                .child(
                    div().w(px(280.)).child(
                        TextField::new("app-lock-pin", &self.lock_pin)
                            .outlined()
                            .label(tr("PIN"))
                            .w_full()
                            .when_some(self.lock_error.clone(), |f, e| f.error(true).supporting_text(e)),
                    ),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .when(biometric, |d| {
                            d.child(
                                MaterialButton::new("app-lock-bio")
                                    .variant(ButtonVariant::Tonal)
                                    .icon(sym("fingerprint"))
                                    .child(tr("Use biometrics"))
                                    .on_click(|_, _, _| {
                                        crate::os::request_biometric_unlock();
                                    }),
                            )
                        })
                        .child(
                            MaterialButton::new("app-lock-go")
                                .variant(ButtonVariant::Filled)
                                .child(tr("Unlock"))
                                .on_click(cx.listener(|this, _, window, cx| this.try_pin(window, cx))),
                        ),
                ),
        )
        .with_priority(100)
        .into_any_element()
    }

    // ---- data ----------------------------------------------------------------------------

    /// Spaces the rail leaves out: any on a Beeper account (per-bridge-login containers that
    /// duplicate the pinned bridges; their rooms show under the bridges and Home), and spaces
    /// carrying bridge info.
    fn is_bridge_space(&self, s: &SpaceEntry) -> bool {
        self.accounts.iter().any(|a| a.meta.id == s.key.account && a.meta.kind == AccountKind::Beeper)
            || self.mgr.inbox().get(&s.key).is_some_and(|r| r.bridge.is_some() || r.is_bridge_management)
    }

    fn filter_accounts(&self) -> Option<Vec<AccountId>> {
        self.rail_filter.map(|a| vec![a])
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.accounts = self.mgr.summaries();
        if self.demo && self.accounts.is_empty() {
            self.accounts = crate::demo::ACCOUNTS.get().cloned().unwrap_or_default();
        }
        // Whatever belonged to an account that has been removed closes with it.
        if !self.demo {
            let gone = |k: &RoomKey| !self.accounts.iter().any(|a| a.meta.id == k.account);
            let stale: Vec<RoomKey> = [self.room.clone(), self.info.as_ref().map(|(v, _)| v.read(cx).room().clone())]
                .into_iter()
                .flatten()
                .chain(match &self.server {
                    Server::Space(k) => Some(k.clone()),
                    _ => None,
                })
                .filter(|k| gone(k))
                .collect();
            for k in stale {
                self.forget_room(&k, cx);
            }
        }
        self.fetch_own_statuses(cx);
        let inbox = self.mgr.inbox();
        // Beeper bridges stay pinned whatever the rail filter says.
        let beeper: Vec<AccountId> =
            self.accounts.iter().filter(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id).collect();
        self.bridges = if self.demo { inbox.bridges(&inbox_accounts(inbox)) } else { inbox.bridges(&beeper) };
        // The Archived chip lists archived chats instead of the rest.
        let archived = self.filter == RoomFilter::Archived;
        let filter = match &self.server {
            Server::Home => {
                InboxFilter { home: true, accounts: self.filter_accounts(), archived, ..Default::default() }
            }
            Server::Bridge(p) => InboxFilter { network: Some(p.clone()), archived, ..Default::default() },
            Server::Space(k) => InboxFilter { space: Some(k.clone()), archived, ..Default::default() },
        };
        self.rooms = inbox.snapshot(&filter);
        self.totals = inbox.totals();
        if let (Some(chat), Some(key)) = (&self.chat, &self.room) {
            if let Some(s) = inbox.get(key) {
                chat.update(cx, |c, cx| {
                    c.set_summary(s);
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    fn on_event(&mut self, e: BackendEvent, cx: &mut Context<Self>) {
        match e {
            BackendEvent::AccountsChanged | BackendEvent::AccountStateChanged { .. } => self.refresh(cx),
            BackendEvent::VerificationRequested { account, user_id, flow_id } => {
                if self.seen_flows.insert(flow_id.clone()) {
                    self.start_verification(account, Some((user_id, flow_id)));
                }
            }
            BackendEvent::OpenRoom(key) => {
                if let Some(s) = self.mgr.inbox().get(&key) {
                    self.server = if let Some(b) = &s.bridge {
                        Server::Bridge(b.protocol.clone())
                    } else if let Some(sp) = s.parent_spaces.first() {
                        Server::Space(RoomKey::new(key.account, sp.clone()))
                    } else {
                        Server::Home
                    };
                    self.pending_open = Some(key);
                }
                self.refresh(cx);
            }
            BackendEvent::IncomingCall { room, caller, room_name, video, call_id } => {
                if self.mgr.notifications().do_not_disturb() {
                    return;
                }
                let fresh = self.ringing.as_ref().is_none_or(|r| r.room != room);
                self.ringing =
                    Some(Ringing { room, caller, room_name, video, call_id, since: std::time::Instant::now() });
                if fresh {
                    self.ring(cx);
                }
                cx.notify();
            }
            BackendEvent::CallEnded { call_id, .. } => {
                if self.ringing.as_ref().is_some_and(|r| r.call_id.as_deref() == Some(call_id.as_str())) {
                    self.stop_ringing(cx);
                }
            }
            BackendEvent::Error { message, .. } => {
                self.toast = Some(message);
                cx.notify();
            }
        }
    }

    fn select_server(&mut self, server: Server, cx: &mut Context<Self>) {
        self.restore_server = None;
        if self.server != server {
            self.nav_gen += 1;
        }
        self.server = server;
        self.switcher_open = false;
        if !self.demo {
            let encoded = encode_server(&self.server);
            let prefs = cx.global_mut::<crate::prefs::Prefs>();
            if prefs.last_server.as_deref() != Some(encoded.as_str()) {
                prefs.last_server = Some(encoded);
                prefs.save();
            }
        }
        if let Server::Space(k) = &self.server {
            self.load_space_children(k.clone(), cx);
        }
        self.refresh(cx);
    }

    /// Restore the last open space/bridge and room from preferences as soon as they appear in the inbox.
    fn try_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.restore_server.clone() {
            let ready = match &target {
                Server::Home => true,
                Server::Bridge(proto) => self.bridges.iter().any(|b| &b.protocol == proto),
                Server::Space(k) => self.spaces.iter().any(|s| &s.key == k),
            };
            if ready {
                self.restore_server = None;
                if self.server != target {
                    self.server = target;
                    if let Server::Space(k) = &self.server {
                        self.load_space_children(k.clone(), cx);
                    }
                    self.refresh(cx);
                }
            }
        }
        if self.room.is_none() {
            if let Some(key) = self.restore_room.clone() {
                if self.mgr.inbox().get(&key).is_some() {
                    self.restore_room = None;
                    let compact = crate::theme::is_compact(window);
                    self.open_room(key, window, cx);
                    if compact {
                        // Snap directly into the restored room on startup (no awkward slide-in).
                        self.panel_spring.snap(0.0);
                        self.mobile_panel = MobilePanel::Center;
                        cx.notify();
                    }
                }
            }
        }
    }

    /// Fetch a space's hierarchy (sub-spaces and rooms not joined yet).
    fn load_space_children(&mut self, space: RoomKey, cx: &mut Context<Self>) {
        let mgr = self.mgr.clone();
        let key = space.clone();
        let task = on_backend(&self.rt, async move { mgr.account(&key.account)?.space_children(&key.room).await });
        cx.spawn(async move |this, cx| {
            if let Some(Ok(children)) = task.await {
                let _ = this.update(cx, |t, cx| {
                    t.space_children.insert(space, children);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// A sub-space or a room of the space that this account has not joined, as a row.
    fn space_child_row(&self, e: &SpaceEntry, corners: OuterCorners, cx: &mut Context<Self>) -> impl IntoElement {
        let radius = |outer: bool| px(if outer { 16. } else { 4. });
        let image = self.avatars.update(cx, |a, cx| a.get(e.key.account, e.avatar_url.as_deref(), cx));
        let mut sub =
            if e.is_space { format!("{} rooms", e.children_count) } else { format!("{} members", e.joined_members) };
        if e.suggested {
            sub = format!("Suggested · {sub}");
        }
        if let Some(t) = &e.topic {
            sub = format!("{sub} · {}", t.lines().next().unwrap_or_default());
        }
        let key = e.key.clone();
        let (joined, is_space) = (e.joined, e.is_space);
        let row = div()
            .id(SharedString::from(format!("child-{}", e.key)))
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .min_h(px(56.))
            .flex()
            .items_center()
            .gap(px(12.))
            .bg(c(SURFACE_HI))
            .rounded_tl(radius(corners[0]))
            .rounded_tr(radius(corners[1]))
            .rounded_br(radius(corners[2]))
            .rounded_bl(radius(corners[3]))
            .child(avatar_or_image(image, e.key.room.as_str(), &e.name, 40.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(typo(div().truncate(), TypeRole::BodyLarge).child(e.name.clone()))
                    .child(typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(sub)),
            );
        if joined && is_space {
            row.cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.select_server(Server::Space(key.clone()), cx)))
                .child(icon("chevron_right", 20., ON_VAR))
                .into_any_element()
        } else {
            let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
            let via = self.space_via();
            row.child(
                MaterialButton::new(SharedString::from(format!("join-{key}")))
                    .variant(ButtonVariant::Tonal)
                    .child(tr("Join"))
                    .on_click(move |_, _, _| {
                        let (mgr, key, via) = (mgr.clone(), key.clone(), via.clone());
                        rt.spawn(async move {
                            if let Ok(a) = mgr.account(&key.account) {
                                let via: Vec<&str> = via.iter().map(String::as_str).collect();
                                if let Err(e) = a.join(key.room.as_str(), &via).await {
                                    tracing::warn!("join failed: {e}");
                                }
                            }
                        });
                    }),
            )
            .into_any_element()
        }
    }

    /// Servers to join a space's rooms through: the space's own server.
    fn space_via(&self) -> Vec<String> {
        match &self.server {
            Server::Space(k) => k.room.server_name().map(|s| vec![s.to_string()]).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn mobile_panel_width(window: &Window) -> f32 {
        (f32::from(window.viewport_size().width) - 72.0).max(200.0)
    }

    fn panel_target_offset(panel: MobilePanel, panel_w: f32) -> f32 {
        match panel {
            MobilePanel::Start => panel_w,
            MobilePanel::Center => 0.0,
            MobilePanel::End => -panel_w,
        }
    }

    /// A room (or space) is gone for this app: left, or its account removed. Close it if it is
    /// open, with its side panels, step off it if it is the space being viewed, and don't
    /// reopen it at the next start.
    fn forget_room(&mut self, key: &RoomKey, cx: &mut Context<Self>) {
        if self.room.as_ref() == Some(key) {
            self.room = None;
            self.chat = None;
            self.thread = None;
            self.mobile_panel = MobilePanel::Start;
            self.panel_dragging = false;
        }
        if self.info.as_ref().is_some_and(|(v, _)| v.read(cx).room() == key) {
            self.info = None;
            if self.mobile_panel == MobilePanel::End {
                self.mobile_panel = if self.room.is_some() { MobilePanel::Center } else { MobilePanel::Start };
            }
        }
        if self.server == Server::Space(key.clone()) {
            self.select_server(Server::Home, cx);
        }
        if !self.demo {
            let prefs = cx.global_mut::<crate::prefs::Prefs>();
            if prefs.last_room.as_deref() == Some(encode_room_key(key).as_str()) {
                prefs.last_room = None;
                prefs.save();
            }
        }
        cx.notify();
    }

    fn set_mobile_panel(&mut self, panel: MobilePanel, window: &Window, cx: &mut Context<Self>) {
        let panel_w = Self::mobile_panel_width(window);
        self.mobile_panel = panel;
        self.panel_dragging = false;
        self.panel_spring.set_target(Self::panel_target_offset(panel, panel_w));
        cx.notify();
    }

    fn open_room(&mut self, key: RoomKey, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_room = None;
        let compact = crate::theme::is_compact(window);
        if self.room.as_ref() == Some(&key) {
            if compact && self.mobile_panel != MobilePanel::Center {
                self.set_mobile_panel(MobilePanel::Center, window, cx);
            }
            return;
        }
        let Some(summary) = self.mgr.inbox().get(&key) else { return };
        if !self.demo {
            let encoded = encode_room_key(&key);
            let prefs = cx.global_mut::<crate::prefs::Prefs>();
            if prefs.last_room.as_deref() != Some(encoded.as_str()) {
                prefs.last_room = Some(encoded);
                prefs.save();
            }
        }
        let had_room = self.room.is_some();
        self.mgr.notifications().set_focused_room(Some(key.clone()));
        let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
        let avatars = self.avatars.clone();
        let chat = cx.new(|cx| ChatView::new(mgr, rt, avatars, summary, None, window, cx));
        self.chat_sub = Some(
            cx.subscribe_in(&chat, window, |this, _, ev: &ChatEvent, window, cx| this.on_chat_event(ev, window, cx)),
        );
        self.thread = None;
        self.info = None;
        self.chat = Some(chat);
        self.room = Some(key);
        if compact {
            let panel_w = Self::mobile_panel_width(window);
            if !had_room {
                // First room opened: start from Start (+panel_w) and spring smoothly into Center (0).
                self.panel_spring.snap(panel_w);
            }
            self.set_mobile_panel(MobilePanel::Center, window, cx);
        } else {
            cx.notify();
        }
    }

    fn open_login(&mut self, reauth: Option<AccountId>, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher_open = false;
        let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
        let view = cx.new(|cx| LoginView::new(mgr, rt, reauth, window, cx));
        let weak = view.downgrade();
        let sub = cx.subscribe_in(&view, window, move |this, _, ev: &LoginEvent, window, cx| {
            match ev {
                LoginEvent::Close => this.close_login(cx),
                LoginEvent::ScanQr => this.open_scanner(ScanTarget::Login(weak.clone()), window, cx),
                LoginEvent::SignedIn(id) => {
                    this.close_login(cx);
                    let id = *id;
                    this.toast = Some("Signed in. Verify this device to read encrypted history.".into());
                    this.start_verification(id, None);
                }
            }
            this.refresh(cx);
        });
        self.login = Some((view, sub));
        cx.notify();
    }

    fn close_login(&mut self, cx: &mut Context<Self>) {
        if let Some((v, _)) = self.login.take() {
            v.update(cx, |v, cx| v.close(cx));
            self.retire(v.into(), cx);
        }
    }

    /// Keep a closed dialog drawn while its close motion plays, then drop it.
    fn retire(&mut self, view: gpui::AnyView, cx: &mut Context<Self>) {
        let id = view.entity_id();
        self.closing.push(view);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            let _ = this.update(cx, |t, cx| {
                t.closing.retain(|v| v.entity_id() != id);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ctrl+K: jump to any conversation on any account by name.
    fn open_quick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx));
        // Focus the field once the dialog has opened (the dialog moves focus into itself first).
        let field = input.clone();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(Duration::from_millis(60)).await;
            let _ = cx.update(|window, cx| field.update(cx, |s, cx| s.focus(window, cx)));
        })
        .detach();
        let sub =
            cx.subscribe_in(&input, window, |this, _, ev: &gpui_kit::component::input::InputEvent, window, cx| {
                use gpui_kit::component::input::InputEvent;
                match ev {
                    InputEvent::Change => {
                        this.quick_sel = 0;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(r) = this.quick_results(cx).get(this.quick_sel).cloned() {
                            // Forwarding, sharing or adding to a space as well as jumping.
                            this.quick_pick(r.key, window, cx);
                        }
                    }
                    _ => {}
                }
            });
        self.quick = Some((input, sub));
        self.quick_sel = 0;
        cx.notify();
    }

    /// A quick-switcher result was chosen: open it, or add it to the space being managed.
    fn quick_pick(&mut self, key: RoomKey, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.quick_target.clone();
        let forward = self.quick_forward.take();
        let share = self.quick_share.take();
        self.close_quick(window, cx);
        if let Some(share) = share {
            self.send_share(key, share, cx);
            return;
        }
        if let Some(content) = forward {
            let mgr = self.mgr.clone();
            let k = key.clone();
            let task = on_backend(&self.rt, async move { mgr.account(&k.account)?.forward(&k.room, content).await });
            cx.spawn(async move |this, cx| {
                let res = task.await;
                let _ = this.update(cx, |t, cx| {
                    t.toast = Some(match res {
                        Some(Ok(())) => "Forwarded".into(),
                        Some(Err(e)) => format!("Couldn't forward: {e}"),
                        None => "Couldn't forward".into(),
                    });
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        match target {
            None => self.wait_and_open(key, cx),
            Some(space) => {
                let mgr = self.mgr.clone();
                let s2 = space.clone();
                let task =
                    on_backend(
                        &self.rt,
                        async move { mgr.account(&s2.account)?.add_to_space(&s2.room, &key.room).await },
                    );
                cx.spawn(async move |this, cx| {
                    let res = task.await;
                    let _ = this.update(cx, |t, cx| {
                        t.toast = Some(match res {
                            Some(Ok(())) => "Added to the space".into(),
                            Some(Err(e)) => format!("Couldn't add it: {e}"),
                            None => "Couldn't add it".into(),
                        });
                        t.load_space_children(space, cx);
                        t.refresh(cx);
                    });
                })
                .detach();
            }
        }
    }

    /// Send what another app shared to `key`, then open that conversation.
    fn send_share(&mut self, key: RoomKey, share: crate::os::SharePayload, cx: &mut Context<Self>) {
        let mgr = self.mgr.clone();
        let k = key.clone();
        let task = on_backend(&self.rt, async move {
            let tl = mgr.account(&k.account)?.timeline(&k.room).await?;
            if let Some(text) = &share.text {
                tl.send_text(text).await?;
            }
            for path in &share.paths {
                tl.send_file(path, None).await?;
            }
            for path in &share.paths {
                let _ = std::fs::remove_file(path);
            }
            Ok::<_, accord_core::Error>(())
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |t, cx| {
                t.toast = Some(match res {
                    Some(Ok(())) => "Shared".into(),
                    Some(Err(e)) => format!("Couldn't share: {e}"),
                    None => "Couldn't share".into(),
                });
                cx.notify();
            });
        })
        .detach();
        self.wait_and_open(key, cx);
    }

    fn close_quick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick = None;
        self.quick_target = None;
        self.quick_forward = None;
        self.quick_share = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Conversations matching the quick switcher's text, best first.
    fn quick_results(&self, cx: &gpui::App) -> Vec<RoomSummary> {
        let Some((input, _)) = &self.quick else { return Vec::new() };
        let q = input.read(cx).value().trim().to_lowercase();
        let mut rooms =
            self.mgr.inbox().snapshot(&InboxFilter { query: (!q.is_empty()).then(|| q.clone()), ..Default::default() });
        // Names that start with the query first, then the rest by activity (already sorted).
        rooms.sort_by_key(|r| !r.name.to_lowercase().starts_with(&q));
        rooms.truncate(8);
        rooms
    }

    fn render_quick(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (input, _) = self.quick.as_ref()?;
        let results = self.quick_results(cx);
        let n = results.len();
        let mut list = div().flex().flex_col().gap(px(2.));
        for (i, r) in results.iter().enumerate() {
            let key = r.key.clone();
            let account = self.accounts.iter().find(|a| a.meta.id == r.key.account).map(|a| a.meta.label.clone());
            let sub = match (&r.bridge, account) {
                (Some(b), Some(a)) => format!("{} · {a}", b.network_name),
                (None, Some(a)) => a,
                (Some(b), None) => b.network_name.clone(),
                (None, None) => String::new(),
            };
            list = list.child(
                ListItem::new(SharedString::from(format!("quick-{}", r.key)), r.name.clone())
                    .supporting(sub)
                    .leading(ListLeading::Monogram(initials(&r.name)))
                    .density(ListDensity::Compact)
                    .segment(list_corners(i, n))
                    .container(SURFACE_HI)
                    .selected(i == self.quick_sel)
                    .on_click(cx.listener(move |this, _, window, cx| this.quick_pick(key.clone(), window, cx))),
            );
        }
        let this = cx.entity().downgrade();
        Some(
            MaterialDialog::new("quick-switcher")
                .modal(true)
                .width(560.)
                .headline(if self.quick_forward.is_some() {
                    "Forward to…"
                } else if self.quick_share.is_some() {
                    "Share to…"
                } else if self.quick_target.is_some() {
                    "Add a room to this space"
                } else {
                    "Jump to a conversation"
                })
                .content(
                    div()
                        .px(px(24.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                            let n = this.quick_results(cx).len().max(1);
                            match ev.keystroke.key.as_str() {
                                "down" => this.quick_sel = (this.quick_sel + 1) % n,
                                "up" => this.quick_sel = (this.quick_sel + n - 1) % n,
                                _ => return,
                            }
                            cx.notify();
                        }))
                        .child(
                            TextField::new("quick-field", input).outlined().label(tr("Search all accounts")).w_full(),
                        )
                        .child(list),
                )
                .on_dismiss(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.close_quick(window, cx));
                }),
        )
    }

    fn on_chat_event(&mut self, ev: &ChatEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            ChatEvent::Forward(content) => {
                self.quick_forward = Some((**content).clone());
                self.open_quick(window, cx);
            }
            ChatEvent::OpenLink(link) => self.open_matrix_link(link.clone(), window, cx),
            ChatEvent::OpenThread(key, root) => {
                let Some(summary) = self.mgr.inbox().get(key) else { return };
                let (mgr, rt, avatars, root) = (self.mgr.clone(), self.rt.clone(), self.avatars.clone(), root.clone());
                let view = cx.new(|cx| ChatView::new(mgr, rt, avatars, summary, Some(root), window, cx));
                let sub = cx.subscribe_in(&view, window, |this, _, ev: &ChatEvent, window, cx| {
                    this.on_chat_event(ev, window, cx)
                });
                self.thread = Some((view, sub));
                if crate::theme::is_compact(window) {
                    self.set_mobile_panel(MobilePanel::End, window, cx);
                } else {
                    cx.notify();
                }
            }
            ChatEvent::SwitchAccount(key) => {
                self.room = None;
                self.open_room(key.clone(), window, cx);
            }
            ChatEvent::CloseThread => {
                self.thread = None;
                cx.notify();
            }
            ChatEvent::MessageUser(account, user) => {
                let (mgr, account, user) = (self.mgr.clone(), *account, user.clone());
                let task = on_backend(&self.rt, async move {
                    let id = mgr.account(&account)?.open_dm(&user).await?;
                    Ok::<_, accord_core::Error>(RoomKey::new(account, id))
                });
                cx.spawn(async move |this, cx| {
                    if let Some(Ok(k)) = task.await {
                        let _ = this.update(cx, |t, cx| t.wait_and_open(k, cx));
                    }
                })
                .detach();
            }
            ChatEvent::Back => {
                let compact = crate::theme::is_compact(window);
                self.go_back(compact, window, cx);
            }
            ChatEvent::OpenJoinRequests(key) => {
                let compact = crate::theme::is_compact(window);
                if !self.info.as_ref().is_some_and(|(v, _)| v.read(cx).room() == key) {
                    self.open_info(key, window, cx);
                }
                if let Some((v, _)) = &self.info {
                    v.update(cx, |v, cx| v.show_join_requests(cx));
                }
                if compact {
                    self.set_mobile_panel(MobilePanel::End, window, cx);
                } else {
                    cx.notify();
                }
            }
            ChatEvent::ToggleInfo(key) => {
                let compact = crate::theme::is_compact(window);
                if compact && self.mobile_panel == MobilePanel::End {
                    self.set_mobile_panel(MobilePanel::Center, window, cx);
                } else if !compact && self.info.as_ref().is_some_and(|(v, _)| v.read(cx).room() == key) {
                    self.info = None;
                    cx.notify();
                } else {
                    self.open_info(key, window, cx);
                    if compact {
                        self.set_mobile_panel(MobilePanel::End, window, cx);
                    } else {
                        cx.notify();
                    }
                }
            }
        }
    }

    /// A Matrix link: open the room (and message) if it is joined on some account, otherwise
    /// offer to join it; a person's link offers a conversation with them.
    fn open_matrix_link(&mut self, link: accord_core::MatrixLink, window: &mut Window, cx: &mut Context<Self>) {
        use accord_core::MatrixLink;
        if let MatrixLink::User(user) = &link {
            self.open_create(window, cx);
            if let Some((v, _)) = &self.create {
                let user = user.clone();
                v.update(cx, |v, cx| v.prefill_dm(user, window, cx));
            }
            return;
        }
        let Some(room) = link.room().map(ToOwned::to_owned) else { return };
        let found = self
            .mgr
            .inbox()
            .snapshot(&InboxFilter { include_spaces: true, ..Default::default() })
            .into_iter()
            .find(|r| r.key.room.as_str() == room || r.canonical_alias.as_deref() == Some(room.as_str()));
        match found {
            Some(r) => {
                self.wait_and_open(r.key.clone(), cx);
                if let MatrixLink::Event { event, .. } = &link {
                    // Once the room is open, bring the message into view.
                    let event = event.clone();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(800)).await;
                        let _ = this.update(cx, |t, cx| {
                            if let Some(chat) = &t.chat {
                                chat.update(cx, |c, cx| c.reveal_event(&event, cx));
                            }
                        });
                    })
                    .detach();
                }
            }
            None => {
                let text = match &link {
                    MatrixLink::Room { room, via } | MatrixLink::Event { room, via, .. } if !via.is_empty() => {
                        format!(
                            "https://matrix.to/#/{room}?{}",
                            via.iter().map(|v| format!("via={v}")).collect::<Vec<_>>().join("&")
                        )
                    }
                    _ => room,
                };
                self.open_create(window, cx);
                if let Some((v, _)) = &self.create {
                    v.update(cx, |v, cx| v.prefill_join(text, window, cx));
                }
            }
        }
    }

    /// Sign in to a network through its Beeper bridge bot: opens the bot's chat (it asks for a
    /// QR scan or a code there).
    fn connect_network(&mut self, protocol: String, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.accounts.iter().find(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id) else {
            self.toast = Some("Add your Beeper account first".into());
            cx.notify();
            return;
        };
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move {
            let room = mgr.account(&id)?.connect_network(&protocol).await?;
            Ok::<_, accord_core::Error>(RoomKey::new(id, room))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |t, cx| match res {
                Some(Ok(key)) => {
                    t.toast = Some("Follow the bridge bot's steps in this chat".into());
                    t.wait_and_open(key, cx);
                }
                Some(Err(e)) => {
                    t.toast = Some(format!("Couldn't reach the bridge: {e}"));
                    cx.notify();
                }
                None => {}
            });
        })
        .detach();
    }

    fn open_bridge_prompt(&mut self, protocol: String, search: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx));
        input.update(cx, |s, cx| s.focus(window, cx));
        self.bridge_prompt = Some((protocol, search, input));
        cx.notify();
    }

    /// "New chat" / "Find people" on a network: the bridge bot does it and answers in its chat.
    /// Look up the custom status message of signed-in accounts not asked yet.
    fn fetch_own_statuses(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            return;
        }
        for a in &self.accounts {
            let id = a.meta.id;
            if !matches!(a.state, AccountState::Syncing) || self.own_status.contains_key(&id) {
                continue;
            }
            self.own_status.insert(id, None);
            let mgr = self.mgr.clone();
            let task = on_backend(&self.rt, async move { mgr.account(&id).ok()?.own_status_message().await });
            cx.spawn(async move |this, cx| {
                if let Some(Some(status)) = task.await {
                    let _ = this.update(cx, |this, cx| {
                        this.own_status.insert(id, Some(status));
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn open_status_prompt(&mut self, account: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.own_status.get(&account).cloned().flatten().unwrap_or_default();
        let input = cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx).default_value(current));
        input.update(cx, |s, cx| s.focus(window, cx));
        self.status_prompt = Some((account, input));
        self.switcher_open = false;
        cx.notify();
    }

    fn save_status(&mut self, account: AccountId, status: Option<String>, cx: &mut Context<Self>) {
        self.status_prompt = None;
        let status = accord_core::normalize_status(status.as_deref());
        let online = crate::prefs::Prefs::get(cx).share_presence;
        let mgr = self.mgr.clone();
        let sent = status.clone();
        let task = on_backend(&self.rt, async move {
            mgr.account(&account)?.set_status_message(sent.as_deref(), online).await
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                this.toast = Some(match res {
                    Some(Ok(())) => {
                        let cleared = status.is_none();
                        this.own_status.insert(account, status);
                        if cleared { "Status cleared".into() } else { "Status updated".into() }
                    }
                    Some(Err(e)) => format!("Couldn't set your status: {e}"),
                    None => "Couldn't set your status".into(),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_status_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (account, input) = self.status_prompt.clone()?;
        let has = self.own_status.get(&account).is_some_and(Option::is_some);
        let mut dialog = MaterialDialog::new("status-prompt")
            .modal(true)
            .width(440.)
            .icon(sym("edit_note"))
            .headline(tr("Set a status"))
            .supporting_text(tr("Shown on your profile card to people who share a room with you."))
            .content(
                div().px(px(24.)).child(
                    TextField::new("status-prompt-field", &input)
                        .outlined()
                        .label(tr("Status message"))
                        .placeholder(tr("What's happening?"))
                        .w_full(),
                ),
            )
            .action(MaterialButton::new("status-cancel").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                cx.listener(|this, _, _, cx| {
                    this.status_prompt = None;
                    cx.notify();
                }),
            ));
        if has {
            dialog = dialog.action(
                MaterialButton::new("status-clear")
                    .variant(ButtonVariant::Text)
                    .child(tr("Clear"))
                    .on_click(cx.listener(move |this, _, _, cx| this.save_status(account, None, cx))),
            );
        }
        Some(
            dialog
                .action(MaterialButton::new("status-save").variant(ButtonVariant::Filled).child(tr("Set")).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let text = input.read(cx).value().to_string();
                        this.save_status(account, Some(text), cx);
                    }),
                ))
                .into_any_element(),
        )
    }

    fn render_bridge_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (proto, search, input) = self.bridge_prompt.clone()?;
        let network =
            self.bridges.iter().find(|n| n.protocol == proto).map(|n| n.name.clone()).unwrap_or(proto.clone());
        let (headline, label, go) = if search {
            (format!("Find people on {network}"), "Name or username", "Search")
        } else {
            (format!("New chat on {network}"), "Phone number, username or ID", "Start chat")
        };
        Some(
            MaterialDialog::new("bridge-prompt")
                .modal(true)
                .width(440.)
                .headline(headline)
                .supporting_text(tr("The network's bridge answers in your chat with it, with links to open."))
                .content(
                    div()
                        .px(px(24.))
                        .child(TextField::new("bridge-prompt-field", &input).outlined().label(label).w_full()),
                )
                .action(
                    MaterialButton::new("bridge-prompt-cancel")
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.bridge_prompt = None;
                            cx.notify();
                        })),
                )
                .action(MaterialButton::new("bridge-prompt-go").variant(ButtonVariant::Filled).child(go).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let text = input.read(cx).value().trim().to_owned();
                        if text.is_empty() {
                            return;
                        }
                        this.bridge_prompt = None;
                        let command = if search { format!("search {text}") } else { format!("start-chat {text}") };
                        this.bridge_command(proto.clone(), command, cx);
                    }),
                ))
                .into_any_element(),
        )
    }

    fn bridge_command(&mut self, protocol: String, command: String, cx: &mut Context<Self>) {
        let Some(id) = self.accounts.iter().find(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id) else {
            self.toast = Some("Add your Beeper account first".into());
            cx.notify();
            return;
        };
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move {
            let room = mgr.account(&id)?.bridge_command(&protocol, &command).await?;
            Ok::<_, accord_core::Error>(RoomKey::new(id, room))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |t, cx| match res {
                Some(Ok(key)) => t.wait_and_open(key, cx),
                Some(Err(e)) => {
                    t.toast = Some(format!("Couldn't reach the bridge: {e}"));
                    cx.notify();
                }
                None => {}
            });
        })
        .detach();
        cx.notify();
    }

    fn open_info(&mut self, key: &RoomKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(summary) = self.mgr.inbox().get(key) else { return };
        let (mgr, rt, avatars) = (self.mgr.clone(), self.rt.clone(), self.avatars.clone());
        let view = cx.new(|cx| RoomInfoView::new(mgr, rt, avatars, summary, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &InfoEvent, window, cx| match ev {
            InfoEvent::Close => {
                this.info = None;
                cx.notify();
            }
            InfoEvent::Verify(key, user) => {
                this.start_verification(key.account, Some((user.clone(), String::new())));
                cx.notify();
            }
            InfoEvent::UserCard(key, member, pos) => {
                if let Some(chat) = &this.chat {
                    chat.update(cx, |c, cx| c.show_member_card(key, member.clone(), *pos, cx));
                }
            }
            InfoEvent::PollHistory(key) => {
                if let Some(chat) = &this.chat {
                    if chat.read(cx).room() == key {
                        chat.update(cx, |c, cx| c.open_poll_history(cx));
                    }
                }
                // Phones: the dialog lives in the conversation, so slide back to it.
                if crate::theme::is_compact(window) {
                    this.set_mobile_panel(MobilePanel::Center, window, cx);
                }
            }
            InfoEvent::Message(key, user) => {
                let (mgr, key, user) = (this.mgr.clone(), key.clone(), user.clone());
                let task = on_backend(&this.rt, async move {
                    let id = mgr.account(&key.account)?.open_dm(&user).await?;
                    Ok::<_, accord_core::Error>(RoomKey::new(key.account, id))
                });
                cx.spawn(async move |this, cx| {
                    if let Some(Ok(k)) = task.await {
                        let _ = this.update(cx, |t, cx| t.wait_and_open(k, cx));
                    }
                })
                .detach();
            }
        });
        self.info = Some((view, sub));
        self.thread = None;
    }

    /// Whether there is an in-app screen/overlay to step back from. When `false` on Android,
    /// Android handles the back gesture directly with its predictive back-to-home animation.
    fn can_go_back(&self, _cx: &Context<Self>) -> bool {
        (self.settings.is_some() && !self.settings_closing)
            || self.login.is_some()
            || self.create.is_some()
            || self.quick.is_some()
            || self.bridge_prompt.is_some()
            || self.status_prompt.is_some()
            || self.confirm_leave.is_some()
            || self.app_sheet_open()
            || self.verify_open
            || self.mobile_panel != MobilePanel::Start
    }

    fn open_app_sheet(&mut self, sheet: AppSheet) {
        self.app_sheet = Some((sheet, std::time::Instant::now()));
        self.app_sheet_closing = None;
    }

    fn app_sheet_open(&self) -> bool {
        self.app_sheet.is_some() && self.app_sheet_closing.is_none()
    }

    /// Start the bottom drawer sliding away; true if one was open.
    fn dismiss_app_sheet(&mut self) -> bool {
        let open = self.app_sheet_open();
        if open {
            self.app_sheet_closing = Some(std::time::Instant::now());
        }
        open
    }

    fn close_settings(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.settings.is_none() || self.settings_closing {
            return;
        }
        self.settings_closing = true;
        if compact {
            self.settings_spring.set_target(1.0);
        } else {
            self.settings_fade = Some(std::time::Instant::now());
        }
        self.refresh(cx);
    }

    /// One step back, as a phone's back gesture does: dialogs, settings (detail → list → close),
    /// right panel (End → Center), then chat (Center → Start).
    fn go_back(&mut self, compact: bool, window: &Window, cx: &mut Context<Self>) -> bool {
        let handled = if let Some(s) = self.settings.as_ref().map(|(s, _)| s.clone()).filter(|_| !self.settings_closing) {
            if s.update(cx, |s, cx| s.go_back(compact, cx)) {
                true
            } else {
                self.close_settings(compact, cx);
                true
            }
        } else if self.thread.as_ref().is_some_and(|(t, _)| t.update(cx, |c, cx| c.close_action_sheet(cx))) {
            true
        } else if self.chat.as_ref().is_some_and(|c| c.update(cx, |c, cx| c.close_action_sheet(cx))) {
            true
        } else if self.dismiss_app_sheet()
            || self.confirm_leave.take().is_some()
            || self.bridge_prompt.take().is_some()
            || self.status_prompt.take().is_some()
            || self.quick.take().is_some()
            || self.login.take().is_some()
            || self.create.take().is_some()
        {
            true
        } else if self.verify_open {
            self.cancel_verify(cx);
            true
        } else if compact && self.mobile_panel == MobilePanel::End {
            self.set_mobile_panel(MobilePanel::Center, window, cx);
            true
        } else if compact && self.mobile_panel == MobilePanel::Center && self.room.is_some() {
            self.set_mobile_panel(MobilePanel::Start, window, cx);
            true
        } else if !compact && self.thread.is_some() {
            self.thread = None;
            true
        } else if !compact && self.info.is_some() {
            self.info = None;
            true
        } else {
            false
        };
        if handled {
            self.refresh(cx);
        }
        handled
    }

    /// Handle horizontal touch swipes on compact screens using Lampcord's 3-panel spring physics
    /// (`DiscordPanels.kt`: `damping=0.85, stiffness=1200`, fling `>400 dp/s`, threshold `45%`).
    fn handle_horizontal_swipe(&mut self, ev: crate::os::HorizontalSwipe, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::theme::is_compact(window)
            || self.login.is_some()
            || self.create.is_some()
            || self.verify_open
            || self.quick.is_some()
            || self.confirm_leave.is_some()
            || self.app_sheet_open()
            || self.bridge_prompt.is_some()
        {
            self.swipe_dx = 0.0;
            self.panel_dragging = false;
            return;
        }
        let w = ev.width.max(1.0);

        // Settings open: swipe right steps back (detail → list → close).
        if self.settings.is_some() && !self.settings_closing {
            match ev.phase {
                crate::os::SwipePhase::Moved => {
                    self.swipe_dx = ev.dx.max(0.0).min(w);
                    cx.notify();
                }
                crate::os::SwipePhase::Cancelled => {
                    self.swipe_dx = 0.0;
                    cx.notify();
                }
                crate::os::SwipePhase::Ended => {
                    let dx = ev.dx;
                    let vx = ev.velocity_x;
                    self.swipe_dx = 0.0;
                    if dx > w * 0.30 || vx > 400.0 {
                        self.go_back(true, window, cx);
                    } else {
                        cx.notify();
                    }
                }
            }
            return;
        }

        // No room selected yet: nothing to swipe to.
        let Some(room_key) = self.room.clone() else {
            self.panel_dragging = false;
            return;
        };

        let panel_w = Self::mobile_panel_width(window);
        match ev.phase {
            crate::os::SwipePhase::Moved => {
                if !self.panel_dragging {
                    self.panel_dragging = true;
                    self.panel_drag_base = self.panel_spring.value;
                    self.panel_spring.last_tick = None;
                }
                let next = (self.panel_drag_base + ev.dx).clamp(-panel_w, panel_w);
                // Lazily mount RoomInfoView as soon as the user drags past Center toward End.
                if next < -1.0 && self.info.is_none() && self.thread.is_none() {
                    self.open_info(&room_key, window, cx);
                }
                self.panel_spring.value = next;
                self.panel_spring.target = next;
                self.panel_spring.velocity = ev.velocity_x;
                cx.notify();
            }
            crate::os::SwipePhase::Cancelled => {
                self.panel_dragging = false;
                self.set_mobile_panel(self.mobile_panel, window, cx);
            }
            crate::os::SwipePhase::Ended => {
                self.panel_dragging = false;
                let offset = self.panel_spring.value;
                let vx = ev.velocity_x;
                let is_fling = vx.abs() > 400.0;
                let next_panel = if is_fling {
                    if vx > 0.0 {
                        match self.mobile_panel {
                            MobilePanel::End => MobilePanel::Center,
                            MobilePanel::Center | MobilePanel::Start => MobilePanel::Start,
                        }
                    } else {
                        match self.mobile_panel {
                            MobilePanel::Start => MobilePanel::Center,
                            MobilePanel::Center | MobilePanel::End => {
                                if self.info.is_none() && self.thread.is_none() {
                                    self.open_info(&room_key, window, cx);
                                }
                                MobilePanel::End
                            }
                        }
                    }
                } else if offset > panel_w * 0.45 {
                    MobilePanel::Start
                } else if offset < -panel_w * 0.45 {
                    if self.info.is_none() && self.thread.is_none() {
                        self.open_info(&room_key, window, cx);
                    }
                    MobilePanel::End
                } else {
                    MobilePanel::Center
                };
                // Inherit finger release momentum for a seamless Lampcord spring settle.
                self.panel_spring.velocity = vx.clamp(-2400.0, 2400.0) * 0.55;
                self.set_mobile_panel(next_panel, window, cx);
            }
        }
    }

    /// Jump to the next (`forward = true`) or previous (`forward = false`) unread conversation.
    fn jump_unread(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let unread_keys: Vec<RoomKey> = self
            .rooms
            .iter()
            .filter(|r| r.unread_notifications > 0 || r.unread_messages > 0 || r.is_marked_unread)
            .map(|r| r.key.clone())
            .collect();
        if unread_keys.is_empty() {
            self.toast = Some("No unread conversations".into());
            cx.notify();
            return;
        }
        let next = match self.room.as_ref().and_then(|cur| unread_keys.iter().position(|k| k == cur)) {
            Some(idx) if forward => unread_keys[(idx + 1) % unread_keys.len()].clone(),
            Some(idx) => unread_keys[(idx + unread_keys.len() - 1) % unread_keys.len()].clone(),
            None if forward => unread_keys[0].clone(),
            None => unread_keys[unread_keys.len() - 1].clone(),
        };
        self.open_room(next, window, cx);
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let compact = crate::theme::is_compact(window);
        if self.settings.is_some() && !self.settings_closing {
            self.close_settings(compact, cx);
            return;
        }
        let account = self.panel_account().map(|a| a.meta.id);
        let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
        let view = cx.new(|cx| SettingsView::new(mgr, rt, account, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &SettingsEvent, window, cx| match ev {
            SettingsEvent::Close => {
                let compact = crate::theme::is_compact(window);
                this.close_settings(compact, cx);
            }
            SettingsEvent::AddAccount => this.open_login(None, window, cx),
            SettingsEvent::OpenRoom(key) => {
                this.settings = None;
                this.settings_closing = false;
                this.wait_and_open(key.clone(), cx);
            }
            SettingsEvent::Verify(id) => {
                this.start_verification(*id, None);
                cx.notify();
            }
            SettingsEvent::LinkDevice(id) => this.open_scanner(ScanTarget::LinkDevice(*id), window, cx),
        });
        self.switcher_open = false;
        self.settings = Some((view, sub));
        self.settings_closing = false;
        self.settings_fade = None;
        if compact {
            self.settings_spring.snap(1.0);
            self.settings_spring.set_target(0.0);
        } else {
            self.settings_spring.snap(0.0);
        }
        crate::os::set_back_enabled(true);
        cx.notify();
    }

    /// The rail's "+": create a room or space (inside the space being viewed, if any), or join one.
    fn open_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher_open = false;
        let parent = match &self.server {
            Server::Space(k) => self.spaces.iter().find(|s| &s.key == k).map(|s| (k.clone(), s.name.clone())),
            _ => None,
        };
        let (mgr, rt, preferred) = (self.mgr.clone(), self.rt.clone(), self.rail_filter);
        let view = cx.new(|cx| CreateView::new(mgr, rt, preferred, parent, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &CreateEvent, window, cx| {
            if let CreateEvent::Connect(proto) = ev {
                let proto = proto.clone();
                if let Some((v, _)) = this.create.take() {
                    v.update(cx, |v, cx| v.close(cx));
                    this.retire(v.into(), cx);
                }
                this.connect_network(proto, window, cx);
                return;
            }
            if let Some((v, _)) = this.create.take() {
                v.update(cx, |v, cx| v.close(cx));
                this.retire(v.into(), cx);
            }
            if let CreateEvent::Done { key, space } = ev {
                if *space {
                    this.server = Server::Space(key.clone());
                    this.room = None;
                    this.chat = None;
                } else {
                    this.wait_and_open(key.clone(), cx);
                }
            }
            this.refresh(cx);
        });
        self.create = Some((view, sub));
        cx.notify();
    }

    /// Open a room as soon as sync has delivered it (a just-created or just-joined room takes a
    /// moment to reach the inbox).
    fn wait_and_open(&mut self, key: RoomKey, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            for _ in 0..100 {
                let found = this
                    .update(cx, |t, cx| {
                        let Some(s) = t.mgr.inbox().get(&key) else { return false };
                        t.server = if let Some(b) = &s.bridge {
                            Server::Bridge(b.protocol.clone())
                        } else if let Some(sp) = s.parent_spaces.first() {
                            Server::Space(RoomKey::new(key.account, sp.clone()))
                        } else {
                            Server::Home
                        };
                        t.pending_open = Some(key.clone());
                        t.refresh(cx);
                        true
                    })
                    .unwrap_or(true);
                if found {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(150)).await;
            }
        })
        .detach();
    }

    /// Emoji / QR verification, either requested by us (`incoming == None`), verifying another
    /// user (`incoming == Some((user, ""))`), or answering an incoming request (`flow` non-empty).
    fn start_verification(&mut self, account: AccountId, incoming: Option<(String, String)>) {
        let (mgr, tx) = (self.mgr.clone(), self.verify_tx.clone());
        // Verifying another person shows their ID; this device, the account's name.
        let label = match &incoming {
            Some((user, flow)) if flow.is_empty() => user.clone(),
            _ => mgr.account(&account).map(|a| a.meta().label).unwrap_or_default(),
        };
        self.rt.spawn(async move {
            use futures::FutureExt;
            let Ok(a) = mgr.account(&account) else { return };
            let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
            let mut cancel_rx = cancel_rx.fuse();
            let is_incoming = matches!(&incoming, Some((_, flow)) if !flow.is_empty());

            let request = match incoming {
                // Verifying another person (outgoing).
                Some((user, flow)) if flow.is_empty() => {
                    let _ = tx.unbounded_send(VerifyMsg::Stage(label.clone(), VerifyStage::Waiting, Some(cancel_tx)));
                    futures::select_biased! {
                        _ = cancel_rx => {
                            let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                            return;
                        }
                        res = a.request_user_verification(&user).fuse() => res,
                    }
                }
                // Incoming verification request from another device or user: ask Accept / Decline first.
                Some((user, flow)) => match a.verification_request(&user, &flow).await {
                    Some(r) => {
                        let own_user = a.meta().user_id == user;
                        let other_user = if own_user { None } else { Some(user) };
                        let (accept_tx, accept_rx) = oneshot::channel::<bool>();
                        let _ = tx.unbounded_send(VerifyMsg::Incoming {
                            label: label.clone(),
                            other_user,
                            accept: accept_tx,
                        });
                        // Wait for Accept/Decline, or for the request to be cancelled / handled elsewhere.
                        let mut changes = r.changes();
                        let mut accept_rx = accept_rx.fuse();
                        let accepted = loop {
                            futures::select_biased! {
                                ans = accept_rx => break ans.unwrap_or(false),
                                s = changes.next().fuse() => match s {
                                    Some(accord_core::matrix_sdk::encryption::verification::VerificationRequestState::Cancelled(_))
                                    | None => {
                                        let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                                        return;
                                    }
                                    Some(accord_core::matrix_sdk::encryption::verification::VerificationRequestState::Done) => {
                                        let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                                        return;
                                    }
                                    _ => {}
                                }
                            }
                        };
                        if !accepted {
                            let _ = r.cancel().await;
                            let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                            return;
                        }
                        let _ = tx.unbounded_send(VerifyMsg::Stage(
                            label.clone(),
                            VerifyStage::Starting,
                            Some(cancel_tx),
                        ));
                        Ok(r)
                    }
                    None => Err(accord_core::Error::Other("request expired".into())),
                },
                // Outgoing self-verification for this device.
                None => {
                    let _ = tx.unbounded_send(VerifyMsg::Stage(label.clone(), VerifyStage::Waiting, Some(cancel_tx)));
                    let ready = futures::select_biased! {
                        _ = cancel_rx => {
                            let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                            return;
                        }
                        res = a.wait_ready(Duration::from_secs(60)).fuse() => res,
                    };
                    if let Err(e) = ready {
                        let _ = tx.unbounded_send(VerifyMsg::Stage(
                            label,
                            VerifyStage::Finished(format!(
                                "Couldn't start verification ({e}). You can try again from Settings → Security."
                            )),
                            None,
                        ));
                        return;
                    }
                    match a.encryption_status().await {
                        Ok(s) if s.device_verified => {
                            let _ = tx.unbounded_send(VerifyMsg::Stage(
                                label,
                                VerifyStage::Finished("This device is already verified.".into()),
                                None,
                            ));
                            return;
                        }
                        _ => {}
                    }
                    futures::select_biased! {
                        _ = cancel_rx => {
                            let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                            return;
                        }
                        res = a.request_self_verification().fuse() => res,
                    }
                }
            };
            let outcome = match request {
                Ok(r) => {
                    let (ask, qr_tx, scan_tx) = (tx.clone(), tx.clone(), tx.clone());
                    // Resolves when the person picks emojis over the QR code; never if no code shows.
                    let (pick_tx, pick_rx) = oneshot::channel::<()>();
                    let pick = Arc::new(std::sync::Mutex::new(Some(pick_tx)));
                    let pick2 = pick.clone();
                    let offer_tx = tx.clone();
                    let (codes_tx, codes_rx) = mpsc::unbounded::<Vec<u8>>();
                    a.run_verification_with_qr(
                        r,
                        move |emojis| {
                            let ask = ask.clone();
                            async move {
                                let (otx, orx) = oneshot::channel();
                                let _ = ask.unbounded_send(VerifyMsg::Ask(emojis, otx));
                                orx.await.unwrap_or(false)
                            }
                        },
                        move |bytes| {
                            if let Some(p) = pick.lock().ok().and_then(|mut p| p.take()) {
                                let _ = qr_tx.unbounded_send(VerifyMsg::Qr(bytes, p));
                            }
                        },
                        async move {
                            if pick_rx.await.is_err() {
                                std::future::pending::<()>().await
                            }
                        },
                        move || {
                            let scan_tx = scan_tx.clone();
                            async move {
                                let (otx, orx) = oneshot::channel();
                                let _ = scan_tx.unbounded_send(VerifyMsg::Scanned(otx));
                                orx.await.unwrap_or(false)
                            }
                        },
                        async move {
                            if cancel_rx.await.is_err() {
                                std::future::pending::<()>().await
                            }
                        },
                        move || {
                            let sas = pick2.lock().ok().and_then(|mut p| p.take());
                            let _ = offer_tx.unbounded_send(VerifyMsg::OfferScan(codes_tx.clone(), sas));
                        },
                        codes_rx,
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            let text = match outcome {
                Ok(VerificationOutcome::UserCancelled) => {
                    let _ = tx.unbounded_send(VerifyMsg::Dismiss);
                    return;
                }
                Ok(VerificationOutcome::Verified) => {
                    if is_incoming {
                        "Verified.".to_owned()
                    } else {
                        "Verified. Encrypted history will unlock in a moment.".to_owned()
                    }
                }
                Ok(VerificationOutcome::Mismatch) => {
                    "The check didn't match, so verification was cancelled.".to_owned()
                }
                Ok(VerificationOutcome::Cancelled { reason }) => format!("Verification cancelled: {reason}"),
                Err(e) => format!("Verification failed: {e}"),
            };
            let _ = tx.unbounded_send(VerifyMsg::Stage(label, VerifyStage::Finished(text), None));
        });
    }

    /// Ring (a two-tone burst every few seconds) until answered, declined or 45 s pass.
    fn ring(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            let going = this
                .update(cx, |this, cx| {
                    let Some(r) = &this.ringing else { return false };
                    if r.since.elapsed() > Duration::from_secs(45) {
                        this.stop_ringing(cx);
                        return false;
                    }
                    let _ =
                        cx.global_mut::<crate::audio::AudioOut>().play("ringtone".into(), &ringtone(), Duration::ZERO);
                    true
                })
                .unwrap_or(false);
            if !going {
                break;
            }
            cx.background_executor().timer(Duration::from_secs(4)).await;
        })
        .detach();
    }

    fn stop_ringing(&mut self, cx: &mut Context<Self>) {
        self.ringing = None;
        let out = cx.global_mut::<crate::audio::AudioOut>();
        if out.current.as_deref() == Some("ringtone") {
            out.stop();
        }
        cx.notify();
    }

    /// The incoming-call card, top centre: join (Element Call in the browser), decline, or silence.
    fn render_ringing(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let r = self.ringing.as_ref()?;
        let (room, call_id) = (r.room.clone(), r.call_id.clone());
        let (room2, mgr) = (r.room.clone(), self.mgr.clone());
        let what = if r.video { "Video call" } else { "Voice call" };
        let where_ = if r.room_name.is_empty() || r.room_name == r.caller {
            what.to_owned()
        } else {
            format!("{what} in {}", r.room_name)
        };
        let card = div()
            .w(px(520.))
            .max_w(gpui::relative(0.9))
            .p(px(16.))
            .rounded(px(28.))
            .bg(c(ColorRole::SURFACE_CONTAINER_HIGH))
            .shadow(gpui_kit_material::tokens::elevation::level3())
            .flex()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .size(px(48.))
                    .rounded_full()
                    .bg(c(PRIMARY_CONT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(if r.video { "videocam" } else { "call" }, 24., ON_PRIMARY_CONT)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(typo(div().truncate(), TypeRole::TitleMedium).child(format!("{} is calling", r.caller)))
                    .child(typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodySmall).child(where_)),
            )
            .when_some(call_id, |d, id| {
                let (mgr, room) = (self.mgr.clone(), room.clone());
                d.child(
                    IconButton::new("call-decline", sym("call_end"), "Decline")
                        .variant(gpui_kit_material::prelude::IconButtonVariant::Filled)
                        .tone(gpui_kit_material::prelude::ButtonTone::Danger)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (mgr, room, id) = (mgr.clone(), room.clone(), id.clone());
                            this.rt.spawn(async move {
                                if let Ok(a) = mgr.account(&room.account) {
                                    let _ = a.decline_call(&room.room, &id).await;
                                }
                            });
                            this.stop_ringing(cx);
                        })),
                )
            })
            .child(
                IconButton::new("call-silence", sym("notifications_off"), "Silence")
                    .on_click(cx.listener(|this, _, _, cx| this.stop_ringing(cx))),
            )
            .child(
                MaterialButton::new("call-join")
                    .variant(ButtonVariant::Filled)
                    .icon(sym("call"))
                    .child(tr("Join"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if crate::os::IN_APP_CALLS {
                            let (mgr, room) = (mgr.clone(), room2.clone());
                            this.rt.spawn(async move {
                                if let Err(e) = crate::os::open_call(mgr, room, true).await {
                                    tracing::warn!("couldn't join the call: {e}");
                                }
                            });
                        } else if let Ok(a) = mgr.account(&room2.account) {
                            cx.open_url(&a.call_link(&room2.room));
                        }
                        this.stop_ringing(cx);
                    })),
            );
        Some(
            div()
                .absolute()
                .top(px(16.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(enter_overlay(card, "ringing", -12.))
                .into_any_element(),
        )
    }

    /// Floating minimized call bar shown while an in-app call is active.
    fn render_active_call_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let call = self.active_call.as_ref()?;
        let room = call.room.clone();
        let pill = div()
            .id("active-call-bar")
            .px(px(14.))
            .py(px(10.))
            .rounded_full()
            .bg(c(ColorRole::SURFACE_CONTAINER_HIGHEST))
            .border_1()
            .border_color(c(ColorRole::OUTLINE_VARIANT))
            .shadow(gpui_kit_material::tokens::elevation::level3())
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .size(px(32.))
                    .rounded_full()
                    .bg(c(PRIMARY_CONT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("call", 18., ON_PRIMARY_CONT)),
            )
            .child(
                div()
                    .max_w(px(220.))
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _, window, cx| {
                        this.open_room(room.clone(), window, cx);
                    }))
                    .child(typo(div().truncate(), TypeRole::LabelLarge).child(call.title.clone()))
                    .child(typo(div().text_color(c(PRIMARY)), TypeRole::BodySmall).child(tr("Call in progress"))),
            )
            .child(
                MaterialButton::new("active-call-focus")
                    .variant(ButtonVariant::Tonal)
                    .child(tr("Show call"))
                    .on_click(|_, _, _| crate::os::focus_active_call()),
            )
            .child(
                IconButton::new("active-call-hangup", sym("call_end"), "Hang up")
                    .variant(gpui_kit_material::prelude::IconButtonVariant::Filled)
                    .tone(gpui_kit_material::prelude::ButtonTone::Danger)
                    .on_click(|_, _, _| crate::os::hangup_active_call()),
            );
        Some(
            div()
                .absolute()
                .bottom(px(20.))
                .right(px(20.))
                .child(enter_overlay(pill, "active-call-bar", 12.))
                .into_any_element(),
        )
    }

    /// The account the user panel shows: the current room's, else the rail filter's, else the first.
    fn panel_account(&self) -> Option<&AccountSummary> {
        let id = self.room.as_ref().map(|k| k.account).or(self.rail_filter).or_else(|| match &self.server {
            Server::Space(k) => Some(k.account),
            Server::Bridge(_) => self.accounts.iter().find(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id),
            Server::Home => None,
        });
        id.and_then(|id| self.accounts.iter().find(|a| a.meta.id == id)).or(self.accounts.first())
    }

    // ---- rendering ---------------------------------------------------------------------------

    /// A server-rail icon. Themed items are M3 Expressive shapes that morph circle → rounded
    /// square (hover) → cookie (selected); brand-coloured ones (networks) are squircles whose
    /// corners and colour ease the same way. The selection pill on the left grows on hover and
    /// on selection. All of it runs on the Material motion tokens.
    #[allow(clippy::too_many_arguments)]
    fn rail_button(
        &self,
        id: SharedString,
        label: SharedString,
        colors: ((gpui::Rgba, gpui::Rgba), (gpui::Rgba, gpui::Rgba)),
        shape_roles: Option<(ColorRole, ColorRole)>,
        selected: bool,
        owner: Option<u32>,
        badge: Option<(String, bool)>,
        content: AnyElement,
        image: Option<Arc<gpui::Image>>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        on_right_click: Option<Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hovered = self.rail_hover.as_ref() == Some(&id);
        let active = if selected {
            1.
        } else if hovered {
            0.5
        } else {
            0.
        };
        let shape = tween(SharedString::from(format!("{id}-act")), active, MotionToken::FastSpatial, window, cx);
        let pill_h = tween(
            SharedString::from(format!("{id}-pill")),
            if selected {
                40.
            } else if hovered {
                20.
            } else {
                0.
            },
            MotionToken::DefaultSpatial,
            window,
            cx,
        );
        let fill = tween(
            SharedString::from(format!("{id}-fill")),
            if selected { 1. } else { 0. },
            MotionToken::DefaultEffects,
            window,
            cx,
        );
        let colors = (mix(colors.0 .0, colors.1 .0, fill), mix(colors.0 .1, colors.1 .1, fill));
        let hover_id = id.clone();
        let tip_id = SharedString::from(format!("{id}-tip"));
        let tip_label = label.clone();
        let button = div()
            .id(id.clone())
            .relative()
            .size_full()
            .accessible(gpui::Role::Button, label.clone())
            .text_color(colors.1)
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(!crate::theme::IS_MOBILE && !crate::theme::is_compact(window), |d| {
                d.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    let now = if *hovered { Some(hover_id.clone()) } else { None };
                    if *hovered || this.rail_hover.as_ref() == Some(&hover_id) {
                        this.rail_hover = now;
                        cx.notify();
                    }
                }))
            })
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .when_some(on_right_click, |d, on_rc| {
                d.on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, _, window, cx| {
                    on_rc(this, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
            });
        let button = match (image, shape_roles) {
            // A space's own picture: a circle that eases to a rounded square.
            (Some(image), _) => {
                button.child(gpui::img(image).size(px(48.)).rounded(px(lerp(24., 14., shape))).flex_none())
            }
            (None, Some((rest_role, selected_role))) => {
                let kind = if selected {
                    ShapeKind::Cookie9Sided
                } else if hovered {
                    ShapeKind::Square
                } else {
                    ShapeKind::Circle
                };
                let spin = tween(
                    SharedString::from(format!("{id}-spin")),
                    if selected { 40. } else { 0. },
                    MotionToken::SlowSpatial,
                    window,
                    cx,
                );
                button
                    .child(
                        div().absolute().inset_0().child(
                            MaterialShape::new(SharedString::from(format!("{id}-shape")), kind)
                                .animated(true)
                                .motion(MotionToken::FastSpatial)
                                .color(if selected { selected_role } else { rest_role })
                                .rotation(spin)
                                .size(48.)
                                .label(label),
                        ),
                    )
                    .child(div().relative().child(content))
            }
            (None, None) => button.rounded(px(lerp(24., 14., shape))).bg(colors.0).child(content),
        };
        let item = div()
            .relative()
            .flex_none()
            .size(px(48.))
            .child(button)
            .when(pill_h > 0.5, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(-14.))
                        .top(px(24. - pill_h / 2.))
                        .w(px(4.))
                        .h(px(pill_h))
                        .rounded_r(px(4.))
                        .bg(c(ON)),
                )
            })
            .when_some(owner, |d, col| {
                d.child(
                    div()
                        .absolute()
                        .left(px(-2.))
                        .top(px(-2.))
                        .size(px(12.))
                        .rounded_full()
                        .border_2()
                        .border_color(c(RAIL))
                        .bg(hex(col)),
                )
            })
            .when_some(badge, |d, (text, mention)| {
                d.child(div().absolute().right(px(-4.)).bottom(px(-2.)).child(count_pill(text, mention)))
            });
        // On mobile/touch, skip MaterialTooltip (hover-only on desktop, and intercepts right-click/long-press).
        if crate::theme::IS_MOBILE || crate::theme::is_compact(window) {
            return item.into_any_element();
        }
        // M3 plain tooltip with the item's name, to the right of the rail.
        MaterialTooltip::plain(tip_id, tip_label)
            .placement(gpui_base::Placement::Right)
            .show_delay(Duration::from_millis(250))
            .trigger(item)
            .into_any_element()
    }

    fn render_rail(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let account_color =
            |id: AccountId| self.accounts.iter().find(|a| a.meta.id == id).map(|a| a.meta.color & 0xFFFFFF);
        let home_unread: u64 = self
            .mgr
            .inbox()
            .snapshot(&InboxFilter {
                home: true,
                unread_only: true,
                accounts: self.filter_accounts(),
                ..Default::default()
            })
            .len() as u64;

        let mobile_sheet = crate::theme::is_compact(window) || crate::theme::IS_MOBILE;
        let mut rail = div()
            .w(px(76.))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .py(px(14.))
            .bg(c(RAIL))
            .child(
                self.rail_button(
                    "rail-home".into(),
                    "Home".into(),
                    ((c(SURFACE_HIER), c(ON)), (c(PRIMARY_CONT), c(ON_PRIMARY_CONT))),
                    Some((SURFACE_HIER, PRIMARY_CONT)),
                    self.server == Server::Home,
                    None,
                    (home_unread > 0).then(|| (home_unread.to_string(), false)),
                    icon("chat_bubble", 24., if self.server == Server::Home { ON_PRIMARY_CONT } else { ON })
                        .into_any_element(),
                    None,
                    |this, _, cx| this.select_server(Server::Home, cx),
                    mobile_sheet.then(|| {
                        Box::new(|this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                            this.open_app_sheet(AppSheet::Home);
                        }) as Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>
                    }),
                    window,
                    cx,
                ),
            )
            .child(div().w(px(32.)).h(px(2.)).rounded_full().bg(c(SELECTED)));

        // Pinned tray of every Beeper bridge.
        if !self.bridges.is_empty() {
            let beeper_color = self
                .accounts
                .iter()
                .find(|a| a.meta.kind == AccountKind::Beeper)
                .map(|a| a.meta.color & 0xFFFFFF)
                .unwrap_or(0x9C8CFF);
            let beeper_account = self.accounts.iter().find(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id);
            // Pinned bridges: always shown, always in this spot, between two dividers.
            let mut tray = div().flex_none().flex().flex_col().items_center().gap(px(10.));
            for n in &self.bridges {
                let selected = self.server == Server::Bridge(n.protocol.clone());
                let (rest, sel) = (network_colors(&n.protocol), network_accent(&n.protocol));
                let colors = ((hex(rest.0), hex(rest.1)), (hex(sel.0), hex(sel.1)));
                let proto = n.protocol.clone();
                // The network's own icon, and a red "!" while it is disconnected.
                let image =
                    beeper_account.and_then(|id| self.avatars.update(cx, |a, cx| a.get(id, n.avatar.as_deref(), cx)));
                let broken = self.bridge_states.get(&n.protocol).is_some_and(|s| !s.ok());
                let label = match self.bridge_states.get(&n.protocol) {
                    Some(s) if !s.ok() => {
                        format!("{} · {}", n.name, s.message.clone().unwrap_or_else(|| "disconnected".into()))
                    }
                    _ => n.name.clone(),
                };
                let bridge_entry = n.clone();
                tray = tray.child(self.rail_button(
                    format!("rail-bridge-{}", n.protocol).into(),
                    label.into(),
                    colors,
                    None,
                    selected,
                    Some(beeper_color),
                    if broken {
                        Some(("!".to_owned(), true))
                    } else {
                        (n.unread_rooms > 0).then(|| (n.unread_rooms.to_string(), false))
                    },
                    div().child(network_letter(&n.protocol, &n.name)).into_any_element(),
                    image,
                    move |this, _, cx| this.select_server(Server::Bridge(proto.clone()), cx),
                    mobile_sheet.then(|| {
                        Box::new(move |this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                            this.open_app_sheet(AppSheet::Bridge(bridge_entry.clone()));
                        }) as Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>
                    }),
                    window,
                    cx,
                ));
            }
            rail = rail.child(tray).child(div().w(px(32.)).h(px(2.)).rounded_full().bg(c(SELECTED)));
        }

        // Matrix spaces (narrowed by the switcher).
        for s in self
            .spaces
            .iter()
            .filter(|s| self.rail_filter.is_none_or(|f| f == s.key.account) && !self.is_bridge_space(s))
        {
            let selected = self.server == Server::Space(s.key.clone());
            let (bg, fg) = avatar_roles(s.key.room.as_str());
            let image = self.avatars.update(cx, |a, cx| a.get(s.key.account, s.avatar_url.as_deref(), cx));
            let key = s.key.clone();
            let menu = self.space_menu(s, cx);
            let space_entry = s.clone();
            let button = self.rail_button(
                format!("rail-space-{}", s.key).into(),
                s.name.clone().into(),
                ((c(bg), c(fg)), (c(ColorRole::SECONDARY_CONTAINER), c(ColorRole::ON_SECONDARY_CONTAINER))),
                Some((bg, ColorRole::SECONDARY_CONTAINER)),
                selected,
                account_color(s.key.account),
                None,
                div().child(initials(&s.name)).into_any_element(),
                image,
                move |this, _, cx| this.select_server(Server::Space(key.clone()), cx),
                mobile_sheet.then(|| {
                    Box::new(move |this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                        this.open_app_sheet(AppSheet::Space(space_entry.clone()));
                    }) as Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>
                }),
                window,
                cx,
            );
            // Right-click (desktop) → context menu; long-press (mobile) → bottom drawer on button directly.
            if mobile_sheet {
                rail = rail.child(button);
            } else {
                rail = rail.child(
                    div()
                        .relative()
                        .child(MaterialContextMenu::new(SharedString::from(format!("space-menu-{}", s.key)), menu))
                        .child(button),
                );
            }
        }

        rail.child(div().flex_1()).child(self.rail_button(
            "rail-add".into(),
            "Create or join a room".into(),
            ((c(SURFACE_HI), c(PRIMARY)), (c(SURFACE_HI), c(PRIMARY))),
            Some((SURFACE_HI, SURFACE_HI)),
            false,
            None,
            None,
            icon("add", 24., PRIMARY).into_any_element(),
            None,
            |this, window, cx| this.open_create(window, cx),
            None,
            window,
            cx,
        ))
    }

    /// A room in the channel panel: an M3 Expressive segmented-list row drawn here so that it
    /// can move. Hover fades its state layer in (effects token); selection fills it with the
    /// secondary container while its inner corners open to match the outer ones (spatial token).
    fn room_row(
        &self,
        r: &RoomSummary,
        corners: OuterCorners,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        const OUTER: f32 = 16.;
        const INNER: f32 = 4.;
        let selected = self.room.as_ref() == Some(&r.key);
        let hovered = self.room_hover.as_ref() == Some(&r.key);
        let id = format!("room-{}", r.key);
        let sel = tween(
            SharedString::from(format!("{id}-sel")),
            if selected { 1. } else { 0. },
            MotionToken::FastSpatial,
            window,
            cx,
        );
        let fill = tween(
            SharedString::from(format!("{id}-fill")),
            if selected { 1. } else { 0. },
            MotionToken::DefaultEffects,
            window,
            cx,
        )
        .clamp(0., 1.);
        let hover = tween(
            SharedString::from(format!("{id}-hover")),
            if hovered { 1. } else { 0. },
            MotionToken::FastEffects,
            window,
            cx,
        )
        .clamp(0., 1.);
        let radius = |outer: bool| px(if outer { OUTER } else { lerp(INNER, OUTER, sel.max(0.)) });

        let base = mix(c(SURFACE_HI), c(ColorRole::SECONDARY_CONTAINER), fill);
        let ink = mix(c(ON), c(ColorRole::ON_SECONDARY_CONTAINER), fill);
        // M3 hover state layer: the content colour at 8 %.
        let bg = mix(base, ink, 0.08 * hover);

        let image = self.avatars.update(cx, |a, cx| a.get(r.key.account, r.avatar_url.as_deref(), cx));
        let person = r.is_dm || r.bridge.is_some() || !r.merged_networks.is_empty();
        let leading = if image.is_some() || person {
            avatar_or_image(image, r.key.room.as_str(), &r.name, 40.)
        } else {
            div()
                .size(px(40.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(icon("tag", 22., ON_VAR))
                .into_any_element()
        };

        let mut preview = r.preview.as_ref().map(|p| match (&p.sender_name, r.is_dm) {
            (Some(n), false) => format!("{n}: {}", p.body),
            _ => p.body.clone(),
        });
        // Merged contacts: say which networks they span.
        if !r.merged_networks.is_empty() {
            let nets = r.merged_networks.iter().map(|b| b.network_name.as_str()).collect::<Vec<_>>().join(" + ");
            preview = Some(match preview {
                Some(p) => format!("{nets} · {p}"),
                None => nets,
            });
        }
        let trailing = if r.unread_mentions > 0 {
            Some((format!("@{}", r.unread_mentions), true))
        } else if r.unread_notifications > 0 {
            Some((r.unread_notifications.to_string(), false))
        } else {
            None
        };
        let unread = r.has_unread();

        let key = r.key.clone();
        let hover_key = r.key.clone();
        let row = div()
            .id(SharedString::from(id.clone()))
            .accessible(gpui::Role::Button, r.name.clone())
            .w_full()
            .min_h(px(if preview.is_some() { 56. } else { 44. }))
            .px(px(12.))
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(12.))
            .bg(bg)
            .text_color(ink)
            .rounded_tl(radius(corners[0]))
            .rounded_tr(radius(corners[1]))
            .rounded_br(radius(corners[2]))
            .rounded_bl(radius(corners[3]))
            .cursor_pointer()
            .when(!crate::theme::IS_MOBILE && !crate::theme::is_compact(window), |d| {
                d.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.room_hover = Some(hover_key.clone());
                    } else if this.room_hover.as_ref() == Some(&hover_key) {
                        this.room_hover = None;
                    }
                    cx.notify();
                }))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open_room(key.clone(), window, cx)))
            .child(leading)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        typo(div().truncate(), TypeRole::BodyLarge)
                            .when(unread, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(r.name.clone()),
                    )
                    .when_some(preview, |d, p| {
                        d.child(
                            typo(div().truncate(), TypeRole::BodyMedium).text_color(mix(c(ON_VAR), ink, fill)).child(p),
                        )
                    }),
            )
            .when_some(trailing, |d, (t, mention)| d.child(count_pill(t, mention)));

        // Right-click (desktop) → Material context menu; long-press (mobile) → bottom drawer.
        if crate::theme::is_compact(window) || crate::theme::IS_MOBILE {
            let room_summary = r.clone();
            div()
                .id(SharedString::from(format!("room-hold-{}", r.key)))
                .relative()
                .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, _, _, cx| {
                    this.open_app_sheet(AppSheet::Room(room_summary.clone()));
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(row)
                .into_any_element()
        } else {
            let menu = self.room_menu(r, cx);
            div()
                .relative()
                .child(MaterialContextMenu::new(SharedString::from(format!("room-menu-{}", r.key)), menu))
                .child(row)
                .into_any_element()
        }
    }

    /// An invitation: who or what it is, with Accept and Decline.
    fn invite_row(&self, r: &RoomSummary, corners: OuterCorners, cx: &mut Context<Self>) -> impl IntoElement {
        const OUTER: f32 = 16.;
        const INNER: f32 = 4.;
        let radius = |outer: bool| px(if outer { OUTER } else { INNER });
        let image = self.avatars.update(cx, |a, cx| a.get(r.key.account, r.avatar_url.as_deref(), cx));
        let (k1, k2) = (r.key.clone(), r.key.clone());
        let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
        let (mgr2, rt2) = (self.mgr.clone(), self.rt.clone());
        div()
            .w_full()
            .px(px(12.))
            .py(px(8.))
            .flex()
            .items_center()
            .gap(px(12.))
            .bg(c(SURFACE_HI))
            .rounded_tl(radius(corners[0]))
            .rounded_tr(radius(corners[1]))
            .rounded_br(radius(corners[2]))
            .rounded_bl(radius(corners[3]))
            .child(avatar_or_image(image, r.key.room.as_str(), &r.name, 40.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(typo(div().truncate(), TypeRole::BodyLarge).child(r.name.clone()))
                    .child(typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(if r.is_dm {
                        "Wants to chat"
                    } else {
                        "Invited you"
                    })),
            )
            .child(
                IconButton::new(SharedString::from(format!("decline-{}", r.key)), sym("close"), "Decline")
                    .on_click(move |_, _, _| run_room_action(&mgr, &rt, k1.clone(), RoomAction::Decline)),
            )
            .child(
                IconButton::new(SharedString::from(format!("accept-{}", r.key)), sym("check"), "Accept")
                    .variant(gpui_kit_material::prelude::IconButtonVariant::Filled)
                    .on_click(move |_, _, _| run_room_action(&mgr2, &rt2, k2.clone(), RoomAction::Accept)),
            )
    }

    /// The room context menu's builder: read state, favourite, low priority, notification level,
    /// copy link and leave.
    fn room_menu(
        &self,
        r: &RoomSummary,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut gpui::App) -> MaterialMenu + 'static {
        use accord_core::RoomNotificationMode as Mode;
        let (mgr, rt, key) = (self.mgr.clone(), self.rt.clone(), r.key.clone());
        let (unread, favourite, low) = (r.has_unread(), r.is_favourite, r.is_low_priority);
        // Archiving is Beeper's (synced with its other apps).
        let beeper = self.accounts.iter().any(|a| a.meta.id == r.key.account && a.meta.kind == AccountKind::Beeper);
        let archived = r.is_archived;
        let mode = r.notification_mode;
        let link =
            format!("https://matrix.to/#/{}", r.canonical_alias.clone().unwrap_or_else(|| r.key.room.to_string()));
        let this = cx.entity().downgrade();
        let summary = r.clone();
        // Viewing a space this room belongs to: it can be taken out of it.
        let in_space = match &self.server {
            Server::Space(k) if r.parent_spaces.contains(&k.room) => Some(k.clone()),
            _ => None,
        };
        let room_name = r.name.clone();
        move |_, cx| {
            // Reminders: preset times, or cancel the one that's set.
            let reminder_at = cx.global::<crate::reminders::Reminders>().at(&key);
            let remind_items: Vec<MaterialMenuItem> = match reminder_at {
                Some(at) => {
                    let k = key.clone();
                    vec![MaterialMenuItem::new(format!("Cancel reminder ({})", crate::reminders::describe(at)))
                        .leading(icon("alarm_off", 20., ON_VAR))
                        .on_click(move |_, _, cx| cx.global_mut::<crate::reminders::Reminders>().cancel(&k))]
                }
                None => crate::reminders::presets(chrono::Local::now())
                    .into_iter()
                    .map(|(label, at)| {
                        let (k, name) = (key.clone(), room_name.clone());
                        MaterialMenuItem::new(tr(label)).leading(icon("alarm", 20., ON_VAR)).on_click(
                            move |_, _, cx| {
                                cx.global_mut::<crate::reminders::Reminders>().set(k.clone(), at, name.clone())
                            },
                        )
                    })
                    .collect(),
            };
            let act = |label: &str, ic: &str, action: RoomAction| {
                let (mgr, rt, key) = (mgr.clone(), rt.clone(), key.clone());
                MaterialMenuItem::new(tr(label))
                    .leading(icon(ic, 20., ON_VAR))
                    .on_click(move |_, _, _| run_room_action(&mgr, &rt, key.clone(), action.clone()))
            };
            let notify =
                |label: &str, ic: &str, m: Option<Mode>| act(label, ic, RoomAction::Notify(m)).selected(mode == m);
            let link = link.clone();
            let (this, summary) = (this.clone(), summary.clone());
            let remove = in_space.clone().map(|space| {
                let (mgr, rt, child) = (mgr.clone(), rt.clone(), summary.key.clone());
                MaterialMenuItem::new(tr("Remove from space")).leading(icon("playlist_remove", 20., ON_VAR)).on_click(
                    move |_, _, _| {
                        let (mgr, space, child) = (mgr.clone(), space.clone(), child.clone());
                        rt.spawn(async move {
                            if let Ok(a) = mgr.account(&space.account) {
                                if let Err(e) = a.remove_from_space(&space.room, &child.room).await {
                                    tracing::warn!("remove from space failed: {e}");
                                }
                            }
                        });
                    },
                )
            });
            MaterialMenu::new(SharedString::from(format!("room-menu-items-{key}")))
                .width(260.)
                .group(
                    MenuGroup::new().items(
                        [
                            if unread {
                                act("Mark as read", "mark_chat_read", RoomAction::MarkRead)
                            } else {
                                act("Mark as unread", "mark_chat_unread", RoomAction::MarkUnread)
                            },
                            if favourite {
                                act("Remove from favourites", "star", RoomAction::Favourite(false))
                            } else {
                                act("Favourite", "star", RoomAction::Favourite(true))
                            },
                            if low {
                                act("Remove from low priority", "low_priority", RoomAction::LowPriority(false))
                            } else {
                                act("Low priority", "low_priority", RoomAction::LowPriority(true))
                            },
                        ]
                        .into_iter()
                        .chain(beeper.then(|| {
                            if archived {
                                act("Unarchive", "unarchive", RoomAction::Archive(false))
                            } else {
                                act("Archive", "archive", RoomAction::Archive(true))
                            }
                        })),
                    ),
                )
                .group(MenuGroup::new().label(tr("Remind me")).items(remind_items))
                .group(MenuGroup::new().label(tr("Notifications")).items([
                    notify("Default", "notifications", None),
                    notify("All messages", "notifications_active", Some(Mode::AllMessages)),
                    notify("Mentions only", "alternate_email", Some(Mode::MentionsAndKeywordsOnly)),
                    notify("Mute", "notifications_off", Some(Mode::Mute)),
                ]))
                .group(MenuGroup::new().items(remove.into_iter().chain(
                    [
                        MaterialMenuItem::new(tr("Copy link")).leading(icon("link", 20., ON_VAR)).on_click(
                            move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone())),
                        ),
                        MaterialMenuItem::new(tr("Leave")).leading(icon("logout", 20., ON_VAR)).on_click(
                            move |_, _, cx| {
                                let summary = summary.clone();
                                let _ = this.update(cx, |this, cx| {
                                    this.confirm_leave = Some(summary);
                                    cx.notify();
                                });
                            },
                        ),
                    ],
                )))
        }
    }

    /// A rail space's right-click menu: read everything in it, its details, its link, leave it.
    fn space_menu(
        &self,
        s: &SpaceEntry,
        cx: &mut Context<Self>,
    ) -> impl Fn(&mut Window, &mut gpui::App) -> MaterialMenu + 'static {
        let (mgr, rt, key) = (self.mgr.clone(), self.rt.clone(), s.key.clone());
        let link =
            format!("https://matrix.to/#/{}", s.canonical_alias.clone().unwrap_or_else(|| s.key.room.to_string()));
        let this = cx.entity().downgrade();
        move |_, _| {
            let (mgr2, rt2, k1, k2, k3) = (mgr.clone(), rt.clone(), key.clone(), key.clone(), key.clone());
            let (t1, t2, link) = (this.clone(), this.clone(), link.clone());
            let mgr3 = mgr.clone();
            MaterialMenu::new(SharedString::from(format!("space-menu-items-{key}")))
                .width(220.)
                .item(MaterialMenuItem::new(tr("Mark all as read")).leading(icon("done_all", 20., ON_VAR)).on_click(
                    move |_, _, _| {
                        let rooms =
                            mgr2.inbox().snapshot(&InboxFilter { space: Some(k1.clone()), ..Default::default() });
                        for r in rooms.into_iter().filter(|r| r.has_unread()) {
                            run_room_action(&mgr2, &rt2, r.key, RoomAction::MarkRead);
                        }
                    },
                ))
                .item(MaterialMenuItem::new(tr("Space details")).leading(icon("info", 20., ON_VAR)).on_click(
                    move |_, window, cx| {
                        let _ = t1.update(cx, |this, cx| {
                            this.select_server(Server::Space(k2.clone()), cx);
                            this.on_chat_event(&ChatEvent::ToggleInfo(k2.clone()), window, cx);
                        });
                    },
                ))
                .item(
                    MaterialMenuItem::new(tr("Copy link"))
                        .leading(icon("link", 20., ON_VAR))
                        .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()))),
                )
                .item(MaterialMenuItem::new(tr("Leave space")).leading(icon("logout", 20., ON_VAR)).on_click(
                    move |_, _, cx| {
                        let Some(summary) = mgr3.inbox().get(&k3) else { return };
                        let _ = t2.update(cx, |this, cx| {
                            this.confirm_leave = Some(summary);
                            cx.notify();
                        });
                    },
                ))
        }
    }

    /// Mobile Lampcord / Material 3 Expressive bottom drawer for space icons and room/channel rows.
    fn render_app_sheet(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        use accord_core::RoomNotificationMode as Mode;
        let (sheet, opened_at) = self.app_sheet.as_ref()?;
        let t = crate::theme::sheet_progress(*opened_at, self.app_sheet_closing, window);
        let scrim_a = ((0.45 * t).clamp(0.0, 1.0) * 255.0) as u32;
        let slide_y = (1.0 - t) * (f32::from(window.viewport_size().height) * 0.85).max(320.0);
        let inset = crate::os::safe_area();

        type SheetAction = (
            &'static str,
            &'static str,
            SharedString,
            bool,
            Box<dyn Fn(&mut AppView, &mut Window, &mut Context<AppView>)>,
        );
        let mut actions: Vec<SheetAction> = Vec::new();
        let (header_avatar, header_title, header_sub, notify_bar): (
            AnyElement,
            String,
            Option<String>,
            Option<AnyElement>,
        ) = match sheet {
            AppSheet::Home => {
                let av = div()
                    .size(px(40.))
                    .rounded_full()
                    .bg(c(PRIMARY_CONT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("chat_bubble", 22., ON_PRIMARY_CONT))
                    .into_any_element();
                actions.push((
                    "as-home-read",
                    "done_all",
                    tr("Mark all unread as read"),
                    false,
                    Box::new(move |this, _, _| {
                        let rooms = this.mgr.inbox().snapshot(&InboxFilter {
                            home: true,
                            unread_only: true,
                            accounts: this.filter_accounts(),
                            ..Default::default()
                        });
                        for r in rooms {
                            run_room_action(&this.mgr, &this.rt, r.key, RoomAction::MarkRead);
                        }
                        this.toast = Some("Marked all as read".into());
                    }),
                ));
                (av, "Home".into(), Some("Direct messages & rooms".into()), None)
            }
            AppSheet::Bridge(n) => {
                let (rest, _) = (network_colors(&n.protocol), network_accent(&n.protocol));
                let beeper_account = self.accounts.iter().find(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id);
                let image = beeper_account.and_then(|id| self.avatars.update(cx, |a, cx| a.get(id, n.avatar.as_deref(), cx)));
                let av = match image {
                    Some(img) => gpui::img(img).size(px(40.)).rounded_full().into_any_element(),
                    None => div()
                        .size(px(40.))
                        .rounded_full()
                        .bg(hex(rest.0))
                        .text_color(hex(rest.1))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(network_letter(&n.protocol, &n.name))
                        .into_any_element(),
                };
                let proto = n.protocol.clone();
                actions.push((
                    "as-bridge-read",
                    "done_all",
                    tr("Mark all as read"),
                    false,
                    Box::new(move |this, _, _| {
                        let rooms = this.mgr.inbox().snapshot(&InboxFilter {
                            network: Some(proto.clone()),
                            unread_only: true,
                            ..Default::default()
                        });
                        for r in rooms {
                            run_room_action(&this.mgr, &this.rt, r.key, RoomAction::MarkRead);
                        }
                        this.toast = Some("Marked all as read".into());
                    }),
                ));
                actions.push((
                    "as-bridge-settings",
                    "settings",
                    tr("Bridge settings"),
                    false,
                    Box::new(move |this, window, cx| {
                        this.open_settings(window, cx);
                    }),
                ));
                let status = self
                    .bridge_states
                    .get(&n.protocol)
                    .map(|s| if s.ok() { "Connected".into() } else { s.message.clone().unwrap_or_else(|| "Disconnected".into()) })
                    .unwrap_or_else(|| "Bridge".into());
                (av, n.name.clone(), Some(status), None)
            }
            AppSheet::Space(s) => {
                let image = self.avatars.update(cx, |a, cx| a.get(s.key.account, s.avatar_url.as_deref(), cx));
                let av = avatar_or_image(image, s.key.room.as_str(), &s.name, 40.).into_any_element();
                let k1 = s.key.clone();
                actions.push((
                    "as-space-read",
                    "done_all",
                    tr("Mark all as read"),
                    false,
                    Box::new(move |this, _, _| {
                        let rooms = this.mgr.inbox().snapshot(&InboxFilter { space: Some(k1.clone()), ..Default::default() });
                        for r in rooms.into_iter().filter(|r| r.has_unread()) {
                            run_room_action(&this.mgr, &this.rt, r.key, RoomAction::MarkRead);
                        }
                    }),
                ));
                let k2 = s.key.clone();
                actions.push((
                    "as-space-info",
                    "info",
                    tr("Space details"),
                    false,
                    Box::new(move |this, window, cx| {
                        this.select_server(Server::Space(k2.clone()), cx);
                        this.on_chat_event(&ChatEvent::ToggleInfo(k2.clone()), window, cx);
                    }),
                ));
                let link = format!(
                    "https://matrix.to/#/{}",
                    s.canonical_alias.clone().unwrap_or_else(|| s.key.room.to_string())
                );
                actions.push((
                    "as-space-link",
                    "link",
                    tr("Copy link"),
                    false,
                    Box::new(move |this, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                        this.toast = Some("Link copied".into());
                    }),
                ));
                let k3 = s.key.clone();
                actions.push((
                    "as-space-leave",
                    "logout",
                    tr("Leave space"),
                    true,
                    Box::new(move |this, _, cx| {
                        if let Some(summary) = this.mgr.inbox().get(&k3) {
                            this.confirm_leave = Some(summary);
                            cx.notify();
                        }
                    }),
                ));
                (av, s.name.clone(), Some("Space".into()), None)
            }
            AppSheet::Room(r) => {
                let image = self.avatars.update(cx, |a, cx| a.get(r.key.account, r.avatar_url.as_deref(), cx));
                let av = avatar_or_image(image, r.key.room.as_str(), &r.name, 40.).into_any_element();
                let key = r.key.clone();
                let (unread, favourite, low) = (r.has_unread(), r.is_favourite, r.is_low_priority);
                let beeper = self
                    .accounts
                    .iter()
                    .any(|a| a.meta.id == r.key.account && a.meta.kind == AccountKind::Beeper);
                let archived = r.is_archived;
                let mode = r.notification_mode;

                // Quick notification mode pill bar.
                let modes: &[(&str, &str, &str, Option<Mode>)] = &[
                    ("as-n-def", "notifications", "Default", None),
                    ("as-n-all", "notifications_active", "All", Some(Mode::AllMessages)),
                    ("as-n-men", "alternate_email", "Mentions", Some(Mode::MentionsAndKeywordsOnly)),
                    ("as-n-mut", "notifications_off", "Mute", Some(Mode::Mute)),
                ];
                let mut pills = div().w_full().flex().items_center().gap(px(6.));
                for &(id, ic, label, m) in modes {
                    let active = mode == m;
                    let k = key.clone();
                    pills = pills.child(
                        div()
                            .id(id)
                            .flex_1()
                            .py(px(10.))
                            .px(px(6.))
                            .rounded(px(16.))
                            .bg(c(if active { PRIMARY_CONT } else { SURFACE_HI }))
                            .text_color(c(if active { ON_PRIMARY_CONT } else { ON }))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.dismiss_app_sheet() {
                                    return;
                                }
                                run_room_action(&this.mgr, &this.rt, k.clone(), RoomAction::Notify(m));
                                cx.notify();
                            }))
                            .child(icon(ic, 20., if active { ON_PRIMARY_CONT } else { ON_VAR }))
                            .child(typo(div(), TypeRole::LabelSmall).child(tr(label))),
                    );
                }

                let k = key.clone();
                actions.push((
                    "as-room-read",
                    if unread { "mark_chat_read" } else { "mark_chat_unread" },
                    tr(if unread { "Mark as read" } else { "Mark as unread" }),
                    false,
                    Box::new(move |this, _, _| {
                        run_room_action(
                            &this.mgr,
                            &this.rt,
                            k.clone(),
                            if unread { RoomAction::MarkRead } else { RoomAction::MarkUnread },
                        );
                    }),
                ));
                let k = key.clone();
                actions.push((
                    "as-room-fav",
                    "star",
                    tr(if favourite { "Remove from favourites" } else { "Favourite" }),
                    false,
                    Box::new(move |this, _, _| {
                        run_room_action(&this.mgr, &this.rt, k.clone(), RoomAction::Favourite(!favourite));
                    }),
                ));
                let k = key.clone();
                actions.push((
                    "as-room-low",
                    "low_priority",
                    tr(if low { "Remove from low priority" } else { "Low priority" }),
                    false,
                    Box::new(move |this, _, _| {
                        run_room_action(&this.mgr, &this.rt, k.clone(), RoomAction::LowPriority(!low));
                    }),
                ));
                if beeper {
                    let k = key.clone();
                    actions.push((
                        "as-room-arch",
                        if archived { "unarchive" } else { "archive" },
                        tr(if archived { "Unarchive" } else { "Archive" }),
                        false,
                        Box::new(move |this, _, _| {
                            run_room_action(&this.mgr, &this.rt, k.clone(), RoomAction::Archive(!archived));
                        }),
                    ));
                }
                if let Some(at) = cx.global::<crate::reminders::Reminders>().at(&key) {
                    let k = key.clone();
                    actions.push((
                        "as-room-unrem",
                        "alarm_off",
                        SharedString::from(format!("Cancel reminder ({})", crate::reminders::describe(at))),
                        false,
                        Box::new(move |_, _, cx| cx.global_mut::<crate::reminders::Reminders>().cancel(&k)),
                    ));
                } else if let Some((preset_label, at)) = crate::reminders::presets(chrono::Local::now()).into_iter().next() {
                    let k = key.clone();
                    let rname = r.name.clone();
                    actions.push((
                        "as-room-rem",
                        "alarm",
                        SharedString::from(format!("Remind me: {preset_label}")),
                        false,
                        Box::new(move |this, _, cx| {
                            cx.global_mut::<crate::reminders::Reminders>().set(k.clone(), at, rname.clone());
                            this.toast = Some(format!("Reminder set ({preset_label})"));
                        }),
                    ));
                }
                if let Server::Space(space) = &self.server {
                    if r.parent_spaces.contains(&space.room) {
                        let space = space.clone();
                        let child = key.clone();
                        actions.push((
                            "as-room-rmspace",
                            "playlist_remove",
                            tr("Remove from space"),
                            false,
                            Box::new(move |this, _, _| {
                                let (mgr, space, child) = (this.mgr.clone(), space.clone(), child.clone());
                                this.rt.spawn(async move {
                                    if let Ok(a) = mgr.account(&space.account) {
                                        let _ = a.remove_from_space(&space.room, &child.room).await;
                                    }
                                });
                            }),
                        ));
                    }
                }
                let link = format!(
                    "https://matrix.to/#/{}",
                    r.canonical_alias.clone().unwrap_or_else(|| r.key.room.to_string())
                );
                actions.push((
                    "as-room-link",
                    "link",
                    tr("Copy link"),
                    false,
                    Box::new(move |this, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                        this.toast = Some("Link copied".into());
                    }),
                ));
                let summary = r.clone();
                actions.push((
                    "as-room-leave",
                    "logout",
                    tr("Leave"),
                    true,
                    Box::new(move |this, _, cx| {
                        this.confirm_leave = Some(summary.clone());
                        cx.notify();
                    }),
                ));
                let sub = if r.is_dm { Some("Direct message".into()) } else { Some("Room".into()) };
                (av, r.name.clone(), sub, Some(pills.into_any_element()))
            }
        };

        let n_actions = actions.len();
        let mut action_list = div().w_full().flex().flex_col().gap(px(2.));
        for (i, (id, ic, label, danger, handler)) in actions.into_iter().enumerate() {
            let first = i == 0;
            let last = i + 1 == n_actions;
            let top_r = if first { px(20.) } else { px(6.) };
            let bot_r = if last { px(20.) } else { px(6.) };
            let fg = if danger { DANGER } else { ON };
            let ic_fg = if danger { DANGER } else { ON_VAR };
            action_list = action_list.child(
                div()
                    .id(id)
                    .w_full()
                    .px(px(16.))
                    .py(px(14.))
                    .bg(c(SURFACE_HI))
                    .rounded_tl(top_r)
                    .rounded_tr(top_r)
                    .rounded_bl(bot_r)
                    .rounded_br(bot_r)
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !this.dismiss_app_sheet() {
                            return;
                        }
                        handler(this, window, cx);
                        cx.notify();
                    }))
                    .child(icon(ic, 22., ic_fg))
                    .child(typo(div().text_color(c(fg)), TypeRole::BodyLarge).child(label)),
            );
        }

        Some(
            div()
                .id("app-sheet-scrim")
                .absolute()
                .inset_0()
                // Nothing under the drawer reacts to the pointer while it is up.
                .occlude()
                .bg(gpui::rgba(scrim_a))
                .flex()
                .flex_col()
                .justify_end()
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.dismiss_app_sheet();
                    cx.notify();
                }))
                .child(
                    div()
                        .id("app-sheet-card")
                        .w_full()
                        .relative()
                        .top(px(slide_y))
                        .pt(px(12.))
                        .pb(px(inset.bottom + 20.))
                        .px(px(16.))
                        .rounded_t(px(28.))
                        .bg(c(ColorRole::SURFACE_CONTAINER_LOW))
                        .shadow(gpui_kit_material::tokens::elevation::level3())
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .justify_center()
                                .child(div().w(px(36.)).h(px(4.)).rounded_full().bg(c(ColorRole::OUTLINE_VARIANT))),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .px(px(4.))
                                .child(header_avatar)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .child(typo(div().truncate(), TypeRole::TitleMedium).child(header_title))
                                        .when_some(header_sub, |d, s| {
                                            d.child(typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall).child(s))
                                        }),
                                ),
                        )
                        .children(notify_bar)
                        .child(action_list),
                )
                .into_any_element(),
        )
    }

    /// A titled M3 Expressive segmented group: rows 2 px apart, outer corners rounded.
    /// The room list's entries for the current view and filter.
    fn build_panel_items(&self) -> Vec<PanelItem> {
        let filter = self.filter;
        let shown: Vec<(usize, &RoomSummary)> = self
            .rooms
            .iter()
            .enumerate()
            .filter(|(_, r)| match filter {
                RoomFilter::All | RoomFilter::Archived => true,
                RoomFilter::Unread => r.has_unread() || r.membership == accord_core::Membership::Invited,
                RoomFilter::People => r.is_dm,
                RoomFilter::Rooms => !r.is_dm,
                RoomFilter::Favourites => r.is_favourite,
            })
            .collect();
        let mut out = Vec::new();
        let group = |out: &mut Vec<PanelItem>, title: &str, rooms: &[(usize, &RoomSummary)]| {
            if rooms.is_empty() {
                return;
            }
            out.push(PanelItem::Label(title.to_owned()));
            let n = rooms.len();
            for (i, (ix, r)) in rooms.iter().enumerate() {
                out.push(PanelItem::Room(*ix, r.key.clone(), list_corners(i, n), r.preview.is_some()));
            }
        };
        let (invites, joined): (Vec<_>, Vec<_>) =
            shown.into_iter().partition(|(_, r)| r.membership == accord_core::Membership::Invited);
        if !invites.is_empty() {
            out.push(PanelItem::Label(format!("{} · {}", tr("Invites"), invites.len())));
            let n = invites.len();
            for (i, (ix, r)) in invites.iter().enumerate() {
                out.push(PanelItem::Invite(*ix, r.key.clone(), list_corners(i, n)));
            }
        }
        // Beeper message requests stay apart until accepted.
        let (requests, joined): (Vec<_>, Vec<_>) =
            joined.into_iter().partition(|(_, r)| r.bridge.as_ref().is_some_and(|b| b.message_request));
        if !requests.is_empty() {
            out.push(PanelItem::Label(format!("{} · {}", tr("Message requests"), requests.len())));
            let n = requests.len();
            for (i, (ix, r)) in requests.iter().enumerate() {
                out.push(PanelItem::Room(*ix, r.key.clone(), list_corners(i, n), r.preview.is_some()));
            }
        }
        // Note to self is yours alone, not a DM: it leads the list, on its own.
        let (notes, joined): (Vec<_>, Vec<_>) = joined.into_iter().partition(|(_, r)| r.is_note_to_self);
        for (ix, r) in &notes {
            out.push(PanelItem::Room(*ix, r.key.clone(), list_corners(0, 1), r.preview.is_some()));
        }
        let favourites: Vec<_> = joined.iter().copied().filter(|(_, r)| r.is_favourite).collect();
        let low: Vec<_> = joined.iter().copied().filter(|(_, r)| !r.is_favourite && r.is_low_priority).collect();
        let rest: Vec<_> = joined.iter().copied().filter(|(_, r)| !r.is_favourite && !r.is_low_priority).collect();
        group(&mut out, if matches!(self.server, Server::Bridge(_)) { "Pinned" } else { "Favourites" }, &favourites);
        match &self.server {
            Server::Home => {
                let (dms, rooms): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(_, r)| r.is_dm);
                group(&mut out, "Direct messages", &dms);
                group(&mut out, "Rooms not in a space", &rooms);
            }
            Server::Bridge(_) => {
                let (dms, groups): (Vec<_>, Vec<_>) =
                    rest.into_iter().partition(|(_, r)| r.is_dm || r.joined_members <= 2);
                group(&mut out, "Groups", &groups);
                group(&mut out, "Direct messages", &dms);
            }
            Server::Space(k) => {
                group(&mut out, "Rooms", &rest);
                // The rest of the space's hierarchy.
                if let Some(children) = self.space_children.get(k) {
                    let subspaces: Vec<usize> =
                        (0..children.len()).filter(|&i| children[i].is_space && children[i].key != *k).collect();
                    let more: Vec<usize> =
                        (0..children.len()).filter(|&i| !children[i].joined && !children[i].is_space).collect();
                    for (title, entries) in [("Subspaces", subspaces), ("More rooms in this space", more)] {
                        if entries.is_empty() {
                            continue;
                        }
                        out.push(PanelItem::Label(title.to_owned()));
                        let n = entries.len();
                        for (i, ix) in entries.into_iter().enumerate() {
                            out.push(PanelItem::Child(ix, children[ix].key.clone(), list_corners(i, n)));
                        }
                    }
                }
            }
        }
        group(&mut out, "Low priority", &low);
        out.push(PanelItem::Bottom);
        out
    }

    /// Rebuild the room list's entries when they changed (and go back to the top on a new view).
    fn sync_panel_list(&mut self) {
        let items = self.build_panel_items();
        if items != self.panel_items {
            self.panel_list.reset(items.len());
            self.panel_items = items;
        }
        if self.panel_gen != self.nav_gen {
            self.panel_gen = self.nav_gen;
            self.panel_list.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(0.) });
        }
    }

    fn render_panel_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.panel_items.get(ix).cloned() else { return div().into_any_element() };
        // Rows are 2 px apart; groups get a little more room.
        match item {
            PanelItem::Label(t) => section_label(t).into_any_element(),
            PanelItem::Invite(i, key, corners) => match self.rooms.get(i).filter(|r| r.key == key).cloned() {
                Some(r) => div().pb(px(2.)).child(self.invite_row(&r, corners, cx)).into_any_element(),
                None => div().into_any_element(),
            },
            PanelItem::Room(i, key, corners, _) => match self.rooms.get(i).filter(|r| r.key == key).cloned() {
                Some(r) => div().pb(px(2.)).child(self.room_row(&r, corners, window, cx)).into_any_element(),
                None => div().into_any_element(),
            },
            PanelItem::Child(i, key, corners) => {
                let entry = match &self.server {
                    Server::Space(k) => {
                        self.space_children.get(k).and_then(|c| c.get(i)).filter(|e| e.key == key).cloned()
                    }
                    _ => None,
                };
                match entry {
                    Some(e) => div().pb(px(2.)).child(self.space_child_row(&e, corners, cx)).into_any_element(),
                    None => div().into_any_element(),
                }
            }
            PanelItem::Bottom => div().h(px(8.)).into_any_element(),
        }
    }

    fn render_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, banner): (String, Option<(u32, u32, String)>) = match &self.server {
            Server::Home => (tr("Home").to_string(), None),
            Server::Bridge(p) => {
                let name =
                    self.bridges.iter().find(|n| &n.protocol == p).map(|n| n.name.clone()).unwrap_or_else(|| p.clone());
                let (bg, _) = network_accent(p);
                let state = match self.bridge_states.get(p) {
                    Some(s) if s.ok() => "connected".to_owned(),
                    Some(s) => s.message.clone().unwrap_or_else(|| s.state.to_lowercase().replace('_', " ")),
                    None => "connected".to_owned(),
                };
                (name.clone(), Some((bg, 0x1A2E2A, format!("via Beeper · {state}"))))
            }
            Server::Space(k) => {
                let s = self.spaces.iter().find(|s| &s.key == k);
                let name = s.map(|s| s.name.clone()).unwrap_or_else(|| "Space".into());
                let acct = self
                    .accounts
                    .iter()
                    .find(|a| a.meta.id == k.account)
                    .map(|a| a.meta.label.clone())
                    .unwrap_or_default();
                let members = s.map(|s| s.joined_members).unwrap_or(0);
                (name, Some((0x5A3418, 0x2A1D3A, format!("{acct} · {members} members"))))
            }
        };

        let list = div().id("room-list").flex_1().min_h(px(0.)).px(px(8.)).child(
            gpui::list(
                self.panel_list.clone(),
                cx.processor(|this, ix, window, cx| this.render_panel_item(ix, window, cx)),
            )
            .size_full(),
        );
        // The filter: a kit FAB menu at the bottom of the list. Its icon is the current
        // filter's; the current choice wears a check.
        let mut choices =
            vec![RoomFilter::All, RoomFilter::Unread, RoomFilter::People, RoomFilter::Rooms, RoomFilter::Favourites];
        if self.accounts.iter().any(|a| a.meta.kind == AccountKind::Beeper) {
            choices.push(RoomFilter::Archived);
        }
        let weak = cx.entity().downgrade();
        let filter_fab = FabMenu::new(
            "room-filter",
            sym(if self.filter == RoomFilter::All { "filter_list" } else { self.filter.icon() }),
            tr("Filter chats"),
        )
        .size(FabSize::Small)
        .open(self.filter_open)
        .on_toggle(cx.listener(|this, open: &bool, _, cx| {
            this.filter_open = *open;
            cx.notify();
        }))
        .items(choices.into_iter().map(|f| {
            let weak = weak.clone();
            let ic = if self.filter == f { "check" } else { f.icon() };
            FabMenuItem::new(SharedString::from(format!("room-filter-{}", f.label())), sym(ic), tr(f.label())).on_click(
                move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.filter = f;
                        this.filter_open = false;
                        this.refresh(cx);
                    });
                },
            )
        }));
        let list = list
            .relative()
            .children(edge_fades(SURFACE, list_overflow(&self.panel_list)))
            .child(div().absolute().bottom(px(12.)).right(px(12.)).child(filter_fab));

        let reconnect = match &self.server {
            Server::Bridge(p) if self.bridge_states.get(p).is_some_and(|s| !s.ok()) => Some(p.clone()),
            _ => None,
        };
        let bridge_proto = match &self.server {
            Server::Bridge(p) => Some(p.clone()),
            _ => None,
        };
        let space_key = match &self.server {
            Server::Space(k) => Some(k.clone()),
            _ => None,
        };
        let header = match banner {
            None => {
                typo(div().px(px(20.)).pt(px(20.)).pb(px(4.)), TypeRole::HeadlineSmall).child(title).into_any_element()
            }
            Some((a, _b, sub)) => div()
                .m(px(8.))
                .h(px(104.))
                .rounded(px(24.))
                .bg(hex(a).opacity(0.32))
                .px(px(16.))
                .py(px(14.))
                .flex()
                .flex_col()
                .justify_end()
                .relative()
                .child(div().text_size(px(20.)).font_weight(FontWeight::EXTRA_BOLD).child(title))
                .child(div().text_size(px(12.)).text_color(hex(0xE8E4F0)).child(sub))
                .when_some(reconnect, |d, proto| {
                    d.child(
                        div().absolute().top(px(8.)).right(px(8.)).child(
                            MaterialButton::new("bridge-reconnect")
                                .variant(ButtonVariant::Filled)
                                .icon(sym("sync"))
                                .child(tr("Reconnect"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.connect_network(proto.clone(), window, cx)
                                })),
                        ),
                    )
                })
                .when_some(bridge_proto, |d, proto| {
                    let p2 = proto.clone();
                    d.child(
                        div()
                            .absolute()
                            .bottom(px(8.))
                            .right(px(8.))
                            .flex()
                            .child(MaterialTooltip::plain("bridge-new-tip", tr("New chat")).trigger(
                                IconButton::new("bridge-new", sym("edit_square"), "New chat").on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_bridge_prompt(proto.clone(), false, window, cx)
                                    },
                                )),
                            ))
                            .child(MaterialTooltip::plain("bridge-find-tip", tr("Find people")).trigger(
                                IconButton::new("bridge-find", sym("person_search"), "Find people").on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.open_bridge_prompt(p2.clone(), true, window, cx)
                                    }),
                                ),
                            )),
                    )
                })
                .when_some(space_key, |d, space| {
                    d.child(div().absolute().top(px(8.)).right(px(8.)).child(
                        IconButton::new("space-add-rooms", sym("playlist_add"), "Add existing rooms").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.quick_target = Some(space.clone());
                                this.open_quick(window, cx);
                            }),
                        ),
                    ))
                })
                .into_any_element(),
        };

        // The content of the selected rail item fades and rises in whenever the selection changes.
        let content = enter(
            div().flex_1().min_h(px(0.)).flex().flex_col().child(header).child(list),
            ("panel-content", self.nav_gen as usize),
            16.,
        );
        let compact = crate::theme::is_compact(window);
        div()
            .when(!compact, |d| d.w(px(300.)).flex_none())
            .when(compact, |d| d.flex_1().min_w(px(0.)))
            .flex()
            .flex_col()
            .bg(c(SURFACE))
            .my(px(8.))
            .mr(px(8.))
            .rounded(px(28.))
            .overflow_hidden()
            .child(content)
            .child(self.render_user_panel(window, cx))
    }

    /// Discord-style user panel: avatar with presence, name and status, unread on the other
    /// accounts, Do-not-disturb and settings. Clicking the account expands the panel upwards
    /// into the account list (no separate menu); the height and fade run on Material tokens.
    fn render_user_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.switcher_open && !self.accounts.is_empty();
        // 48 px tall when closed, 16 px above the window's bottom edge: the same as the composer.
        let shell = || div().m(px(8.)).p(px(4.)).rounded(px(24.)).bg(c(SURFACE_HI)).flex().flex_col();
        let Some(acc) = self.panel_account().cloned() else {
            return shell()
                .items_center()
                .child(
                    MaterialButton::new("user-panel-add")
                        .variant(ButtonVariant::Tonal)
                        .icon(sym("person_add"))
                        .child(tr("Add an account"))
                        .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx))),
                )
                .into_any_element();
        };
        let (status_color, status_text) = match &acc.state {
            AccountState::Syncing => (OK, "Online"),
            AccountState::Initialising => (ON_MUTED, "Connecting…"),
            AccountState::Offline => (WARN, "Offline"),
            AccountState::NeedsReauth { .. } => (DANGER, "Sign in again"),
            AccountState::Disabled => (ON_MUTED, "Paused"),
            AccountState::Error(_) => (DANGER, "Error"),
        };
        // Unread on *other* accounts.
        let others: Vec<(String, bool)> = self
            .accounts
            .iter()
            .filter(|a| a.meta.id != acc.meta.id)
            .filter_map(|a| {
                let u = self.totals.per_account.get(&a.meta.id)?;
                let letter = a.meta.label.chars().next().unwrap_or('?');
                if u.mentions > 0 {
                    Some((format!("{letter} @{}", u.mentions), true))
                } else if u.rooms > 0 {
                    Some((format!("{letter} {}", u.rooms), false))
                } else {
                    None
                }
            })
            .collect();
        let name = acc.display_name.clone().unwrap_or_else(|| acc.meta.label.clone());
        let dnd = self.mgr.notifications().do_not_disturb();
        let syncing = matches!(acc.state, AccountState::Syncing);

        let (drawer, drawer_h) = self.render_account_drawer(cx);
        let t = tween("user-panel-open", if open { 1. } else { 0. }, MotionToken::DefaultSpatial, window, cx).max(0.);
        let fade =
            tween("user-panel-fade", if open { 1. } else { 0. }, MotionToken::FastEffects, window, cx).clamp(0., 1.);
        let chevron = tween("user-panel-chevron", if open { 180. } else { 0. }, MotionToken::FastSpatial, window, cx);

        let identity_hover =
            tween("user-panel-hover", if self.panel_hover { 1. } else { 0. }, MotionToken::FastEffects, window, cx)
                .clamp(0., 1.);
        let identity = div()
            .id("user-panel")
            .accessible(gpui::Role::Button, "Account panel")
            .flex_1()
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(40.))
            .px(px(4.))
            .rounded(px(20.))
            .cursor_pointer()
            .bg(mix(c(SURFACE_HIER).opacity(0.), c(SURFACE_HIER), identity_hover))
            .when(!crate::theme::IS_MOBILE && !crate::theme::is_compact(window), |d| {
                d.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.panel_hover = *hovered;
                    cx.notify();
                }))
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.switcher_open = !this.switcher_open;
                cx.notify();
            }))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child({
                        let image = self.avatars.update(cx, |a, cx| a.get(acc.meta.id, acc.avatar_url.as_deref(), cx));
                        let avatar = Avatar::new("user-avatar", name.clone()).size(32.);
                        match image {
                            Some(i) => avatar.image(i),
                            None => avatar.monogram(initials(&name)),
                        }
                    })
                    .child(
                        div()
                            .absolute()
                            .right(px(-1.))
                            .bottom(px(-1.))
                            .size(px(12.))
                            .rounded_full()
                            .border_2()
                            .border_color(c(SURFACE_HI))
                            .bg(c(status_color)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(px(0.))
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(typo(div().truncate().min_w(px(0.)), TypeRole::TitleSmall).child(name))
                            .child(div().flex_none().child(icon("expand_less", 16., ON_VAR).with_transformation(
                                gpui::Transformation::rotate(gpui::radians(chevron.to_radians())),
                            ))),
                    )
                    .child(
                        typo(div().truncate(), TypeRole::BodySmall)
                            .text_color(c(if syncing { ON_VAR } else { status_color }))
                            .child(if syncing {
                                // Your custom status message, else your Matrix ID.
                                self.own_status
                                    .get(&acc.meta.id)
                                    .cloned()
                                    .flatten()
                                    .unwrap_or_else(|| acc.meta.user_id.clone())
                            } else {
                                status_text.to_owned()
                            }),
                    ),
            )
            .children(others.into_iter().map(|(text, mention)| count_pill(text, mention)));

        let bar = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(identity)
            .child(
                IconButton::new("dnd", sym(if dnd { "notifications_off" } else { "notifications" }), "Do not disturb")
                    .toggle(true)
                    .selected(dnd)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let n = this.mgr.notifications();
                        n.set_do_not_disturb(!n.do_not_disturb());
                        this.toast = Some(if n.do_not_disturb() {
                            "Do not disturb is on".into()
                        } else {
                            "Notifications are on".into()
                        });
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("settings", sym("settings"), "Settings")
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            );

        shell()
            .child(
                div()
                    .h(px(drawer_h * t))
                    .overflow_hidden()
                    .opacity(fade)
                    .flex()
                    .flex_col()
                    .justify_end()
                    .child(div().flex_none().h(px(drawer_h)).child(drawer)),
            )
            .child(bar)
            .into_any_element()
    }

    /// The account list the user panel expands into, and its natural height (the panel animates
    /// its height, so every row here has a fixed height).
    fn render_account_drawer(&self, cx: &mut Context<Self>) -> (AnyElement, f32) {
        const ROW: f32 = 56.;
        const ACTION: f32 = 48.;
        const GAP: f32 = 2.;
        let mut rows: Vec<ListItem> = vec![ListItem::new("sw-all", tr("All accounts"))
            .supporting(tr("Spaces from every account"))
            .leading(ListLeading::Radio(self.rail_filter.is_none()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.rail_filter = None;
                this.switcher_open = false;
                this.refresh(cx);
            }))];
        for a in &self.accounts {
            let id = a.meta.id;
            let needs = matches!(a.state, AccountState::NeedsReauth { .. });
            let u = self.totals.per_account.get(&id).copied().unwrap_or_default();
            let mut item = ListItem::new(SharedString::from(format!("sw-{id}")), a.meta.label.clone())
                .supporting(a.meta.user_id.clone())
                .leading(ListLeading::Radio(self.rail_filter == Some(id)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if needs {
                        this.open_login(Some(id), window, cx);
                        return;
                    }
                    this.rail_filter = Some(id);
                    this.switcher_open = false;
                    if let Server::Space(k) = &this.server {
                        if k.account != id {
                            this.server = Server::Home;
                            this.nav_gen += 1;
                        }
                    }
                    this.refresh(cx);
                }));
            if needs {
                item = item.trailing_text("Sign in");
            } else if u.mentions > 0 {
                item = item.trailing_text(format!("@{}", u.mentions));
            } else if u.rooms > 0 {
                item = item.trailing_text(u.rooms.to_string());
            }
            rows.push(item);
        }
        // M3 Expressive segmented list: large outer corners, small inner ones where rows meet.
        let n = rows.len();
        let accounts = div().flex().flex_col().gap(px(GAP)).children(rows.into_iter().enumerate().map(|(i, item)| {
            div()
                .h(px(ROW))
                .child(item.density(ListDensity::Compact).segment(list_corners(i, n)).container(SURFACE_HIER))
        }));

        // M3 Expressive connected button group (plain actions), filling the drawer's width.
        let verify_target = self.panel_account().map(|a| a.meta.id);
        let mut options = vec![("add", "Add account")];
        if verify_target.is_some() {
            options.push(("status", "Status"));
            options.push(("verify", "Verify"));
        }
        let this = cx.entity().downgrade();
        let group = ConnectedButtonGroup::new("account-actions", "Account actions")
            .selection(GroupSelection::None)
            .options(options)
            .icon("add", sym("person_add"))
            .icon("verify", sym("verified_user"))
            .icon("status", sym("edit_note"))
            .full_width()
            .on_activate(move |value, window, cx| {
                let value = value.clone();
                let _ = this.update(cx, |this, cx| match value.as_ref() {
                    "add" => this.open_login(None, window, cx),
                    "status" => {
                        if let Some(id) = verify_target {
                            this.open_status_prompt(id, window, cx);
                        }
                    }
                    "verify" => {
                        if let Some(id) = verify_target {
                            this.switcher_open = false;
                            this.start_verification(id, None);
                            cx.notify();
                        }
                    }
                    _ => {}
                });
            });
        let actions = div().h(px(ACTION)).w_full().flex().items_center().child(div().w_full().child(group));

        const TOP: f32 = 2.;
        const BOTTOM: f32 = 8.;
        let height = TOP + n as f32 * ROW + (n.saturating_sub(1)) as f32 * GAP + 8. + ACTION + BOTTOM;
        let el = div()
            .flex()
            .flex_col()
            .child(div().h(px(TOP)))
            .child(accounts)
            .child(div().h(px(8.)))
            .child(actions)
            .child(div().h(px(BOTTOM)))
            .into_any_element();
        (el, height)
    }

    fn render_verify(&self, v: &VerifyPrompt, cx: &mut Context<Self>) -> impl IntoElement {
        let mut dialog = MaterialDialog::new("verify-dialog").modal(self.verify_open).icon(sym("verified_user"));
        dialog = match &v.stage {
            VerifyStage::Incoming { other_user } => {
                let (headline, body) = match other_user {
                    Some(u) => (
                        format!("Verify {u}"),
                        format!("{u} wants to verify their encryption keys with you."),
                    ),
                    None => (
                        format!("Verify another device · {}", v.label),
                        tr("Another device signed in to your account wants to verify. Accept to compare emojis.")
                            .to_string(),
                    ),
                };
                dialog
                    .width(520.)
                    .headline(headline)
                    .supporting_text(body)
                    .action(
                        MaterialButton::new("v-inc-no")
                            .variant(ButtonVariant::Text)
                            .child(tr("Decline"))
                            .on_click(cx.listener(|this, _, _, cx| this.answer_verify(false, cx))),
                    )
                    .action(
                        MaterialButton::new("v-inc-yes")
                            .variant(ButtonVariant::Filled)
                            .child(tr("Accept"))
                            .on_click(cx.listener(|this, _, _, cx| this.answer_verify(true, cx))),
                    )
            }
            VerifyStage::Waiting if v.label.starts_with('@') => dialog
                .width(560.)
                .headline(format!("Verify {}", v.label))
                .supporting_text(tr("They need to accept the request in their app. Then you'll both compare emojis."))
                .content(
                    div()
                        .flex()
                        .justify_center()
                        .py(px(8.))
                        .child(LoadingIndicator::new("verify-wait-user", "Waiting")),
                )
                .action(
                    MaterialButton::new("v-cancel-user")
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_verify(cx))),
                ),
            VerifyStage::Waiting => dialog
                .width(560.)
                .headline(format!("Verify this device · {}", v.label))
                .supporting_text(tr("Accept the request on another signed-in device, such as your phone."))
                .content(
                    div().flex().justify_center().py(px(8.)).child(LoadingIndicator::new("verify-wait", "Waiting")),
                )
                .action(
                    MaterialButton::new("v-cancel-wait")
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_verify(cx))),
                ),
            VerifyStage::Starting => dialog
                .width(520.)
                .headline(format!("Device verification · {}", v.label))
                .supporting_text(tr("Starting verification with the other device…"))
                .content(
                    div().flex().justify_center().py(px(8.)).child(LoadingIndicator::new("verify-start", "Starting")),
                )
                .action(
                    MaterialButton::new("v-cancel-start")
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_verify(cx))),
                ),
            VerifyStage::Qr(bytes) => dialog
                .width(560.)
                .headline(if v.label.starts_with('@') {
                    format!("Verify {}", v.label)
                } else {
                    "Verify this device".into()
                })
                .supporting_text(tr("Scan this code with the other device, or compare emojis instead."))
                .content(div().flex().justify_center().py(px(8.)).child(crate::login::qr_image(bytes)))
                .when(v.scan.is_some(), |d| {
                    d.action(
                        MaterialButton::new("v-scan-theirs")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("qr_code_scanner"))
                            .child(tr("Scan theirs"))
                            .on_click(cx.listener(|this, _, window, cx| this.scan_for_verification(window, cx))),
                    )
                })
                .action(
                    MaterialButton::new("v-cancel-qr")
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_verify(cx))),
                )
                .action(
                    MaterialButton::new("v-sas")
                        .variant(ButtonVariant::Text)
                        .child(tr("Compare emojis instead"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(v) = &mut this.verify {
                                if let Some(tx) = v.want_sas.take() {
                                    let _ = tx.send(());
                                }
                                v.stage = VerifyStage::Starting;
                            }
                            cx.notify();
                        })),
                ),
            VerifyStage::ScanOffer => dialog
                .width(520.)
                .headline(format!("Device verification · {}", v.label))
                .supporting_text(tr("Scan the QR code shown on the other device, or compare emojis instead."))
                .action(
                    MaterialButton::new("v-cancel-scan")
                        .variant(ButtonVariant::Text)
                        .child(tr("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_verify(cx))),
                )
                .action(
                    MaterialButton::new("v-sas-scan")
                        .variant(ButtonVariant::Text)
                        .child(tr("Compare emojis"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(v) = &mut this.verify {
                                if let Some(tx) = v.want_sas.take() {
                                    let _ = tx.send(());
                                }
                                v.stage = VerifyStage::Starting;
                            }
                            cx.notify();
                        })),
                )
                .action(
                    MaterialButton::new("v-scan-open")
                        .variant(ButtonVariant::Filled)
                        .icon(sym("qr_code_scanner"))
                        .child(tr("Scan QR code"))
                        .on_click(cx.listener(|this, _, window, cx| this.scan_for_verification(window, cx))),
                ),
            VerifyStage::Scanned => dialog
                .width(480.)
                .headline(tr("Code scanned"))
                .supporting_text(tr("Does the other device say it scanned the code and the check passed?"))
                .action(
                    MaterialButton::new("v-scan-no")
                        .variant(ButtonVariant::Text)
                        .child(tr("No"))
                        .on_click(cx.listener(|this, _, _, cx| this.answer_verify(false, cx))),
                )
                .action(
                    MaterialButton::new("v-scan-yes")
                        .variant(ButtonVariant::Filled)
                        .child(tr("Yes"))
                        .on_click(cx.listener(|this, _, _, cx| this.answer_verify(true, cx))),
                ),
            VerifyStage::Compare(emojis) => dialog
                .width(820.)
                .headline(tr("Compare emojis"))
                .supporting_text(tr("Your other device should show the same seven, in the same order."))
                .content(div().flex().flex_wrap().justify_center().gap(px(8.)).children(emojis.iter().map(|e| {
                    div()
                        .w(px(96.))
                        .py(px(16.))
                        .rounded(px(24.))
                        .bg(c(SURFACE_HI))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.))
                        .child(div().text_size(px(40.)).child(e.symbol.clone()))
                        .child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelMedium).child(e.description.clone()))
                })))
                .action(
                    MaterialButton::new("v-no")
                        .variant(ButtonVariant::Text)
                        .child(tr("They don't match"))
                        .on_click(cx.listener(|this, _, _, cx| this.answer_verify(false, cx))),
                )
                .action(
                    MaterialButton::new("v-yes")
                        .variant(ButtonVariant::Filled)
                        .child(tr("They match"))
                        .on_click(cx.listener(|this, _, _, cx| this.answer_verify(true, cx))),
                ),
            VerifyStage::Finished(text) => {
                dialog.width(480.).headline(tr("Device verification")).supporting_text(text.clone()).action(
                    MaterialButton::new("v-close").variant(ButtonVariant::Filled).child(tr("Done")).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.close_verify(cx);
                        }),
                    ),
                )
            }
        };
        dialog
    }

    fn answer_verify(&mut self, yes: bool, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.verify {
            if let Some(tx) = v.answer.take() {
                let _ = tx.send(yes);
            }
            v.stage = VerifyStage::Starting;
        }
        cx.notify();
    }

    fn cancel_verify(&mut self, cx: &mut Context<Self>) {
        crate::os::keep_alive(false);
        if let Some(v) = &mut self.verify {
            if let Some(tx) = v.cancel.take() {
                let _ = tx.send(());
            }
        }
        self.close_verify(cx);
    }

    fn close_verify(&mut self, cx: &mut Context<Self>) {
        self.verify_open = false;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            let _ = this.update(cx, |t, cx| {
                if !t.verify_open {
                    t.verify = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn render_empty_main(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let no_accounts = self.accounts.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(16.))
            .child(gpui::img(logo_image()).size(px(96.)))
            .child(typo(div(), TypeRole::HeadlineSmall).child(tr(if no_accounts {
                "Welcome to Accord"
            } else {
                "Pick a conversation"
            })))
            .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyLarge).child(tr(if no_accounts {
                "Add your Beeper and Matrix accounts. They all stay signed in at once."
            } else {
                "Your chats from every account, in one place."
            })))
            .when(no_accounts, |d| {
                d.child(
                    ExtendedFab::new("welcome-add", sym("person_add"), "Add account")
                        .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx))),
                )
            })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RoomFilter {
    All,
    Unread,
    People,
    Rooms,
    Favourites,
    Archived,
}

impl RoomFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All chats",
            Self::Unread => "Unread",
            Self::People => "People",
            Self::Rooms => "Rooms",
            Self::Favourites => "Favourites",
            Self::Archived => "Archived",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::All => "forum",
            Self::Unread => "mark_chat_unread",
            Self::People => "person",
            Self::Rooms => "tag",
            Self::Favourites => "star",
            Self::Archived => "archive",
        }
    }
}

/// A one-shot room action, run on the account that owns the room.
#[derive(Clone)]
enum RoomAction {
    MarkRead,
    MarkUnread,
    Favourite(bool),
    LowPriority(bool),
    Notify(Option<accord_core::RoomNotificationMode>),
    Leave,
    Accept,
    Decline,
    Archive(bool),
    /// Leave, then remove the room from the room list for good.
    LeaveAndForget,
}

fn run_room_action(mgr: &Arc<AccountManager>, rt: &Handle, key: RoomKey, action: RoomAction) {
    let mgr = mgr.clone();
    rt.spawn(async move {
        let Ok(a) = mgr.account(&key.account) else { return };
        let room = &key.room;
        let result = match action {
            RoomAction::MarkRead => a.mark_room_read(room).await,
            RoomAction::MarkUnread => a.set_marked_unread(room, true).await,
            RoomAction::Favourite(on) => a.set_favourite(room, on).await,
            RoomAction::LowPriority(on) => a.set_low_priority(room, on).await,
            RoomAction::Notify(mode) => a.set_notification_mode(room, mode).await,
            RoomAction::Leave => a.leave(room).await,
            RoomAction::Accept => a.accept_invite(room).await,
            RoomAction::Decline => a.decline_invite(room).await,
            RoomAction::Archive(on) => a.set_archived(room, on).await,
            RoomAction::LeaveAndForget => match a.leave(room).await {
                Ok(()) => a.forget(room).await,
                Err(e) => Err(e),
            },
        };
        if let Err(e) = result {
            tracing::warn!("room action failed: {e}");
        }
    });
}

/// Accord's app icon (assets/logo), decoded once.
pub(crate) fn logo_image() -> Arc<gpui::Image> {
    static LOGO: std::sync::OnceLock<Arc<gpui::Image>> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            include_bytes!("../assets/logo/png/accord-icon-256.png").to_vec(),
        ))
    })
    .clone()
}

/// The conversation pane: a floating, rounded card. It paints its own background; GPUI clips
/// children to rectangles only, so nothing inside may paint into its corners.
fn card() -> gpui::Div {
    div().flex_1().min_w(px(0.)).my(px(8.)).mr(px(8.)).rounded(px(28.)).bg(c(BG)).overflow_hidden()
}

fn inbox_accounts(inbox: &accord_core::UnifiedInbox) -> Vec<AccountId> {
    let mut v: Vec<AccountId> = inbox
        .snapshot(&InboxFilter {
            include_spaces: true,
            include_bridge_management: true,
            include_left: true,
            ..Default::default()
        })
        .into_iter()
        .map(|r| r.key.account)
        .collect();
    v.sort();
    v.dedup();
    v
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(key) = self.pending_open.take() {
            self.open_room(key, window, cx);
        }
        self.sync_panel_list();
        // A phone-sized close interrupted by the window growing: finish it as a fade instead.
        if self.settings_closing && self.settings_fade.is_none() && !crate::theme::is_compact(window) {
            self.settings_fade = Some(std::time::Instant::now());
        }
        if self.settings_fade.is_some_and(|t| t.elapsed() >= SETTINGS_FADE) {
            self.settings = None;
            self.settings_closing = false;
            self.settings_fade = None;
        }
        if crate::theme::sheet_gone(self.app_sheet_closing) {
            self.app_sheet = None;
            self.app_sheet_closing = None;
        }
        // A newly opened conversation (or the empty state) fades and rises into the card.
        let phone = crate::theme::is_compact(window);
        let main = match (&self.chat, &self.room) {
            (Some(chat), Some(key)) if phone => div()
                .flex_1()
                .min_w(px(0.))
                .size_full()
                .bg(c(BG))
                .overflow_hidden()
                .child(chat.clone())
                .into_any_element(),
            (Some(chat), Some(key)) => card()
                .child(enter(div().size_full().child(chat.clone()), SharedString::from(format!("chat-{key}")), 12.))
                .into_any_element(),
            _ => card()
                .child(enter(div().size_full().child(self.render_empty_main(cx)), "chat-empty", 12.))
                .into_any_element(),
        };

        // Tell Android whether an in-app back destination exists (otherwise Android plays its
        // native predictive back-to-home animation).
        crate::os::set_back_enabled(self.can_go_back(cx));

        let compact = crate::theme::is_compact(window);
        let info = self.info.as_ref().map(|(v, _)| v.clone());
        let thread = self.thread.as_ref().map(|(v, _)| v.clone());

        // Step Lampcord-style springs on compact screens.
        if compact {
            if !self.panel_dragging && self.panel_spring.step(0.35, 2.0) {
                window.request_animation_frame();
            }
            if self.settings.is_some() {
                let moving = self.settings_spring.step(0.002, 0.01);
                if moving {
                    window.request_animation_frame();
                } else if self.settings_closing && self.settings_spring.value >= 0.99 {
                    self.settings = None;
                    self.settings_closing = false;
                }
            }
        }

        // Desktop side panels slide in from the right edge and back out (spatial token); the
        // last view stays drawn until it has gone.
        if let Some(v) = &info {
            self.info_last = Some(v.clone());
        }
        if let Some(v) = &thread {
            self.thread_last = Some(v.clone());
        }
        let info_t = tween("info-slide", f32::from(u8::from(info.is_some())), MotionToken::DefaultSpatial, window, cx);
        let thread_t =
            tween("thread-slide", f32::from(u8::from(thread.is_some())), MotionToken::DefaultSpatial, window, cx);
        if info_t <= 0.01 && info.is_none() {
            self.info_last = None;
        }
        if thread_t <= 0.01 && thread.is_none() {
            self.thread_last = None;
        }
        let slide = |v: AnyElement, w: f32, t: f32| {
            let t = t.clamp(0., 1.);
            div().flex_none().h_full().w(px((w + 8.) * t)).overflow_hidden().child(
                div()
                    .relative()
                    .left(px((w + 8.) * (1. - t)))
                    .w(px(w))
                    .h_full()
                    .py(px(8.))
                    .child(div().size_full().rounded(px(28.)).bg(c(BG)).overflow_hidden().child(v)),
            )
        };

        // Clear of the phone's status and navigation bars.
        let inset = crate::os::safe_area();
        let vw = f32::from(window.viewport_size().width).max(320.0);
        let vh = f32::from(window.viewport_size().height).max(480.0);
        let panel_w = Self::mobile_panel_width(window);

        // Lampcord DiscordPanels.kt expressive 3-panel math (compact screens):
        //   offset in [-panel_w, +panel_w] (+panel_w = Start/list, 0 = Center/chat, -panel_w = End/info)
        let back_p = if compact && self.settings.is_none() { self.back_progress } else { 0.0 };
        let back_offset = if back_p > 0.0 {
            match self.mobile_panel {
                MobilePanel::Center => back_p * panel_w * 0.45,
                MobilePanel::End => back_p * panel_w * 0.45,
                MobilePanel::Start => 0.0,
            }
        } else {
            0.0
        };
        let panel_offset = if !compact || self.room.is_none() {
            panel_w
        } else {
            (self.panel_spring.value + back_offset).clamp(-panel_w, panel_w)
        };
        let progress = (panel_offset / panel_w).clamp(-1.0, 1.0);
        let abs_p = progress.abs();
        let start_visible = !compact || self.room.is_none() || progress > 0.001 || self.mobile_panel == MobilePanel::Start;
        let end_panel_view = thread.as_ref().map(|v| v.clone().into_any_element()).or_else(|| info.as_ref().map(|v| v.clone().into_any_element()));
        let end_visible = compact && self.room.is_some() && end_panel_view.is_some() && (progress < -0.001 || self.mobile_panel == MobilePanel::End);
        let mut main = Some(main);

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .flex()
            .when(!compact, |d| d.pt(px(inset.top)).pb(px(inset.bottom)))
            .pl(px(inset.left))
            .pr(px(inset.right))
            .track_focus(&self.focus)
            // App-wide shortcuts, from wherever focus is.
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                let primary = k.modifiers.control || k.modifiers.platform;
                match k.key.as_str() {
                    "k" if primary && !k.modifiers.shift && !k.modifiers.alt => {
                        if this.quick.is_some() {
                            this.close_quick(window, cx);
                        } else {
                            this.open_quick(window, cx);
                        }
                        cx.stop_propagation();
                    }
                    "f" if primary && !k.modifiers.shift && !k.modifiers.alt => {
                        if let Some(chat) = &this.chat {
                            chat.update(cx, |c, cx| c.open_search(window, cx));
                            cx.stop_propagation();
                        }
                    }
                    "," if primary && !k.modifiers.alt => {
                        this.open_settings(window, cx);
                        cx.stop_propagation();
                    }
                    "m" if primary && k.modifiers.shift && !k.modifiers.alt => {
                        let n = this.mgr.notifications();
                        let next = !n.do_not_disturb();
                        n.set_do_not_disturb(next);
                        this.toast = Some(if next { "Do not disturb is on" } else { "Do not disturb is off" }.into());
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "down" if k.modifiers.alt && k.modifiers.shift => {
                        this.jump_unread(true, window, cx);
                        cx.stop_propagation();
                    }
                    "up" if k.modifiers.alt && k.modifiers.shift => {
                        this.jump_unread(false, window, cx);
                        cx.stop_propagation();
                    }
                    "escape" if k.modifiers.shift => {
                        if let Some(chat) = &this.chat {
                            chat.read(cx).mark_current_read();
                            this.toast = Some("Marked as read".into());
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }))
            .bg(c(RAIL))
            .text_color(c(ON))
            // Desktop: classic multi-pane row.
            .when(!compact, |d| {
                d.child(self.render_rail(window, cx))
                    .child(self.render_panel(window, cx))
                    .children(main.take())
                    .when_some(self.info_last.clone(), |d, v| d.child(slide(v.into_any_element(), 380., info_t)))
                    .when_some(self.thread_last.clone(), |d, v| d.child(slide(v.into_any_element(), 420., thread_t)))
            })
            // Mobile: Lampcord DiscordPanels 3-panel layout (Start behind left, End behind right,
            // Center chat card gliding on top with expressive parallax, dynamic corner radius and scrim).
            .when(compact, |d| {
                if self.room.is_none() {
                    // Root screen with no room opened yet: full-width server/channel list.
                    d.pt(px(inset.top))
                        .pb(px(inset.bottom))
                        .child(self.render_rail(window, cx))
                        .child(self.render_panel(window, cx))
                } else {
                    let start_x = (progress - 1.0) * (panel_w * 0.30);
                    let end_p = (-progress).clamp(0.0, 1.0);
                    let end_x = (1.0 - end_p) * (panel_w * 0.30);
                    let corner_r = 16.0 * abs_p;
                    let scrim_alpha = ((abs_p * 0.45).clamp(0.0, 1.0) * 255.0) as u32;
                    d.child(
                        div()
                            .size_full()
                            .relative()
                            .overflow_hidden()
                            // 1. Start panel (Server / Channel list) — 30% expressive parallax behind Center.
                            .when(start_visible, |c_div| {
                                c_div.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left(px(start_x))
                                        .w(px(panel_w))
                                        .pt(px(inset.top))
                                        .pb(px(inset.bottom))
                                        .bg(c(RAIL))
                                        .overflow_hidden()
                                        .flex()
                                        .child(self.render_rail(window, cx))
                                        .child(self.render_panel(window, cx)),
                                )
                            })
                            // 2. End panel (Room Info / Thread) — 30% expressive parallax behind Center on right.
                            .when_some(end_panel_view.filter(|_| end_visible), |c_div, v| {
                                c_div.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .right(px(-end_x))
                                        .w(px(panel_w))
                                        .pt(px(inset.top))
                                        .pb(px(inset.bottom))
                                        .bg(c(BG))
                                        .overflow_hidden()
                                        .child(v),
                                )
                            })
                            // 3. Center panel (Chat) — full-bleed edge-to-edge (header extends behind
                            // status bar, composer extends behind gesture bar), gliding on top by `panel_offset`.
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(panel_offset))
                                    .w(px(vw - inset.left - inset.right))
                                    .when(corner_r > 0.5, |el| el.rounded_t(px(corner_r)))
                                    .overflow_hidden()
                                    .when(abs_p > 0.01, |el| el.shadow(gpui_kit_material::tokens::elevation::level3()))
                                    .bg(c(BG))
                                    .flex()
                                    .children(main.take())
                                    .when(abs_p > 0.01, |el| {
                                        el.child(
                                            div()
                                                .id("mobile-center-scrim")
                                                .absolute()
                                                .inset_0()
                                                .bg(gpui::rgba(scrim_alpha))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.set_mobile_panel(MobilePanel::Center, window, cx);
                                                })),
                                        )
                                    }),
                            ),
                    )
                }
            })
            .when_some(self.login.as_ref().map(|(v, _)| v.clone()), |d, v| d.child(v))
            .when_some(self.create.as_ref().map(|(v, _)| v.clone()), |d, v| d.child(v))
            .when_some(self.verify.as_ref(), |d, v| d.child(self.render_verify(v, cx)))
            // Settings: Lampcord Phoenix bringUp/bringDown vertical spring on phones,
            // or a centered dialog over a scrim on desktop.
            .when_some(self.settings.as_ref().map(|(v, _)| v.clone()), |d, v| {
                if compact {
                    let s_y = self.settings_spring.value.clamp(0.0, 1.0) * vh;
                    let s_back = self.back_progress;
                    let s_swipe = self.swipe_dx.max(0.0);
                    let s_shift = if s_swipe > 0.0 {
                        s_swipe
                    } else if s_back > 0.0 {
                        s_back * 72.0 * if self.back_edge == 0 { 1.0 } else { -1.0 }
                    } else {
                        0.0
                    };
                    let s_inset = if s_back > 0.0 { s_back * 14.0 } else { 0.0 };
                    let s_peeling = s_back > 0.0 || s_swipe > 0.0 || s_y > 1.0;
                    d.child(
                        gpui::deferred(
                            div()
                                .id("settings-mobile-root")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .when(s_peeling, |d| d.bg(gpui::rgba(0x00000038)))
                                .child(
                                    div()
                                        .id("settings-mobile-sheet")
                                        .absolute()
                                        .top(px(s_y + s_inset))
                                        .bottom(px(-s_y + s_inset))
                                        .left(px(s_shift))
                                        .right(px(-s_shift))
                                        .when(s_peeling, |d| {
                                            d.rounded(px(24.))
                                                .shadow(gpui_kit_material::tokens::elevation::level3())
                                        })
                                        .overflow_hidden()
                                        .bg(c(BG))
                                        .child(v),
                                ),
                        )
                        .with_priority(10),
                    )
                } else {
                    // Fading out after closing: the dialog sinks a little as it goes.
                    let out = self.settings_fade.map_or(0., |t| {
                        window.request_animation_frame();
                        let x = (t.elapsed().as_secs_f32() / SETTINGS_FADE.as_secs_f32()).clamp(0., 1.);
                        x * x
                    });
                    let scrim = (f32::from(0x52u8) * (1. - out)) as u32;
                    d.child(
                        gpui::deferred(
                            div()
                                .id("settings-scrim")
                                .absolute()
                                .inset_0()
                                // Nothing under the scrim reacts to the pointer (no stray tooltips).
                                .occlude()
                                .bg(gpui::rgba(scrim))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| this.close_settings(false, cx)))
                                .opacity(1. - out)
                                .child(enter_overlay(
                                    div()
                                        .id("settings-dialog")
                                        .relative()
                                        .top(px(24. * out))
                                        .w(px(1180.))
                                        .h(px(800.))
                                        .max_w(gpui::relative(0.96))
                                        .max_h(gpui::relative(0.94))
                                        .rounded(px(32.))
                                        .overflow_hidden()
                                        .shadow(gpui_kit_material::tokens::elevation::level3())
                                        // Clicks inside the dialog stay inside it.
                                        .on_click(|_, _, cx| cx.stop_propagation())
                                        .child(v),
                                    "settings-dialog",
                                    16.,
                                )),
                        )
                        .with_priority(10),
                    )
                }
            })
            .children(self.closing.iter().cloned())
            .children(self.render_quick(cx))
            .children(self.render_bridge_prompt(cx))
            .children(self.render_status_prompt(cx))
            .when_some(self.confirm_leave.clone(), |d, r| {
                let this = cx.entity().downgrade();
                d.child(
                    MaterialDialog::new("confirm-leave")
                        .modal(true)
                        .width(380.)
                        .headline(format!("Leave {}?", r.name))
                        .supporting_text(if r.is_dm {
                            "The conversation disappears from your list. You can be invited back."
                        } else {
                            "You will need an invite or the address to join again."
                        })
                        .on_dismiss(move |_, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.confirm_leave = None;
                                cx.notify();
                            });
                        })
                        .action(
                            MaterialButton::new("leave-cancel")
                                .variant(ButtonVariant::Text)
                                .child(tr("Cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_leave = None;
                                    cx.notify();
                                })),
                        )
                        .action({
                            let r2 = r.clone();
                            MaterialButton::new("leave-forget")
                                .variant(ButtonVariant::Text)
                                .child(tr("Leave and forget"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    run_room_action(&this.mgr, &this.rt, r2.key.clone(), RoomAction::LeaveAndForget);
                                    this.forget_room(&r2.key, cx);
                                    this.confirm_leave = None;
                                    cx.notify();
                                }))
                        })
                        .action(
                            MaterialButton::new("leave-confirm")
                                .variant(ButtonVariant::Filled)
                                .child(tr("Leave"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    run_room_action(&this.mgr, &this.rt, r.key.clone(), RoomAction::Leave);
                                    this.forget_room(&r.key, cx);
                                    this.confirm_leave = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .children(self.render_ringing(cx))
            .children(self.render_active_call_bar(cx))
            .children(self.render_app_sheet(window, cx))
            .when(self.is_offline(), |d| {
                // Offline: say so, and that what you write will go out later.
                d.child(
                    div().absolute().bottom(px(88.)).left_0().right_0().flex().justify_center().child(enter(
                        div()
                            .id("offline-banner")
                            .px(px(16.))
                            .py(px(8.))
                            .rounded_full()
                            .bg(c(ColorRole::INVERSE_SURFACE))
                            .text_color(c(ColorRole::INVERSE_ON_SURFACE))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("cloud_off", 18., ColorRole::INVERSE_ON_SURFACE))
                            .child(
                                typo(div(), TypeRole::BodyMedium)
                                    .child(tr("You're offline. Messages will send when you're back online.")),
                            ),
                        "offline-banner-in",
                        12.,
                    )),
                )
            })
            .children(self.render_link(cx))
            .children(self.render_capabilities(cx))
            .children(self.render_scanner(window, cx))
            .when(self.locked, |d| d.child(self.render_lock(cx)))
            .when_some(self.toast.clone(), |d, t| {
                // Top centre; dismisses itself after the short duration (or with its close button).
                let this = cx.entity().downgrade();
                // A server asking for its terms to be accepted: link them, and stay until handled.
                let consent = accord_core::consent_uri(&t);
                let message = if consent.is_some() {
                    "Your server wants you to accept its terms before you continue.".to_owned()
                } else {
                    t
                };
                let mut bar = Snackbar::new("toast", message).open(true).duration(if consent.is_some() {
                    SnackbarDuration::Indefinite
                } else {
                    SnackbarDuration::Short
                });
                if let Some(url) = consent {
                    bar = bar.action("Review terms", move |_, _, cx| cx.open_url(&url));
                }
                d.child(
                    div().absolute().top(px(16.)).left_0().right_0().flex().justify_center().child(
                        bar.close(
                            "Dismiss",
                            cx.listener(|this, _, _, cx| {
                                this.toast = None;
                                cx.notify();
                            }),
                        )
                        .on_dismiss(move |_, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.toast = None;
                                cx.notify();
                            });
                        }),
                    ),
                )
            })
    }
}

/// How long the desktop Settings dialog takes to fade out.
const SETTINGS_FADE: std::time::Duration = std::time::Duration::from_millis(160);

/// Two seconds of a two-tone ring (440 + 480 Hz, as phones ring), fading in and out.
fn ringtone() -> crate::audio::Clip {
    static CLIP: std::sync::OnceLock<crate::audio::Clip> = std::sync::OnceLock::new();
    CLIP.get_or_init(|| {
        let rate = 48_000u32;
        let samples: Vec<f32> = (0..rate * 2)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let env = (t * 20.).min(1.) * ((2. - t) * 20.).min(1.);
                let tone = (t * 440. * std::f32::consts::TAU).sin() + (t * 480. * std::f32::consts::TAU).sin();
                tone * 0.12 * env
            })
            .collect();
        crate::audio::Clip { samples: samples.into(), channels: 1, rate }
    })
    .clone()
}

fn encode_room_key(k: &RoomKey) -> String {
    format!("{}|{}", k.account, k.room)
}

fn decode_room_key(s: &str) -> Option<RoomKey> {
    let (acc, room) = s.split_once('|')?;
    let account: AccountId = acc.parse().ok()?;
    let room = accord_core::matrix_sdk::ruma::RoomId::parse(room).ok()?;
    Some(RoomKey::new(account, room))
}

fn encode_server(s: &Server) -> String {
    match s {
        Server::Home => "home".into(),
        Server::Bridge(p) => format!("bridge:{p}"),
        Server::Space(k) => format!("space:{}", encode_room_key(k)),
    }
}

fn decode_server(s: &str) -> Option<Server> {
    if s == "home" {
        Some(Server::Home)
    } else if let Some(p) = s.strip_prefix("bridge:") {
        (!p.is_empty()).then(|| Server::Bridge(p.to_owned()))
    } else if let Some(rest) = s.strip_prefix("space:") {
        decode_room_key(rest).map(Server::Space)
    } else {
        None
    }
}

#[cfg(test)]
mod restore_tests {
    use super::{decode_room_key, decode_server, encode_room_key, encode_server, Server};
    use accord_core::{AccountId, RoomKey};

    #[test]
    fn round_trips_last_server_and_room() {
        let acc = AccountId::new();
        let rid = accord_core::matrix_sdk::ruma::RoomId::parse("!abc:example.org").unwrap();
        let key = RoomKey::new(acc, rid);
        assert_eq!(decode_room_key(&encode_room_key(&key)), Some(key.clone()));
        assert_eq!(decode_server(&encode_server(&Server::Home)), Some(Server::Home));
        assert_eq!(
            decode_server(&encode_server(&Server::Bridge("whatsapp".into()))),
            Some(Server::Bridge("whatsapp".into()))
        );
        assert_eq!(
            decode_server(&encode_server(&Server::Space(key.clone()))),
            Some(Server::Space(key))
        );
    }
}
