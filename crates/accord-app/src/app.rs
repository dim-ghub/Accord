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
        Avatar, ButtonVariant, ExtendedFab, IconButton, ListDensity, ListItem, ListLeading, LoadingIndicator,
        MaterialButton, MaterialDialog, MaterialDivider, Snackbar, SnackbarPosition,
    },
    shapes::{MaterialShape, ShapeKind},
    tokens::typography::TypeRole,
    tokens::{
        elevation,
        shape::{list_corners, OuterCorners},
    },
};

use crate::{
    bridge::on_backend,
    chat::ChatView,
    create::{CreateEvent, CreateView},
    login::{LoginEvent, LoginView},
    theme::*,
};

#[derive(Clone, PartialEq)]
enum Server {
    Home,
    Bridge(String),
    Space(RoomKey),
}

enum VerifyStage {
    Waiting,
    Compare(Vec<SasEmoji>),
    Finished(String),
}

struct VerifyPrompt {
    label: String,
    stage: VerifyStage,
    answer: Option<oneshot::Sender<bool>>,
}

enum VerifyMsg {
    Stage(String, VerifyStage),
    Ask(Vec<SasEmoji>, oneshot::Sender<bool>),
}

pub struct AppView {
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
    login: Option<(Entity<LoginView>, Subscription)>,
    create: Option<(Entity<CreateView>, Subscription)>,
    verify: Option<VerifyPrompt>,
    verify_tx: mpsc::UnboundedSender<VerifyMsg>,
    seen_flows: HashSet<String>,
    toast: Option<String>,
    pending_open: Option<RoomKey>,
    demo: bool,
}

impl AppView {
    pub fn new(mgr: Arc<AccountManager>, rt: Handle, demo: bool, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Inbox changes → re-read (coalesced to ~10 fps).
        let mut sub = mgr.inbox().subscribe();
        cx.spawn(async move |this, cx| {
            while sub.next().await.is_some() {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                if this.update(cx, |t, cx| t.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Backend events.
        let mut events = mgr.subscribe();
        cx.spawn(async move |this, cx| loop {
            match events.recv().await {
                Ok(e) => {
                    if this.update(cx, |t, cx| t.on_event(e, cx)).is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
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

        // Verification prompts from backend tasks.
        let (verify_tx, mut verify_rx) = mpsc::unbounded::<VerifyMsg>();
        cx.spawn(async move |this, cx| {
            while let Some(m) = verify_rx.next().await {
                if this
                    .update(cx, |t, cx| {
                        match m {
                            VerifyMsg::Stage(label, stage) => {
                                t.verify = Some(VerifyPrompt { label, stage, answer: None });
                            }
                            VerifyMsg::Ask(emojis, tx) => {
                                let label = t.verify.as_ref().map(|v| v.label.clone()).unwrap_or_default();
                                t.verify =
                                    Some(VerifyPrompt { label, stage: VerifyStage::Compare(emojis), answer: Some(tx) });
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

        let mut this = Self {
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
            login: None,
            create: None,
            verify: None,
            verify_tx,
            seen_flows: HashSet::new(),
            toast: None,
            pending_open: None,
            demo,
        };
        this.refresh(cx);
        this
    }

    // ---- data ----------------------------------------------------------------------------

    fn filter_accounts(&self) -> Option<Vec<AccountId>> {
        self.rail_filter.map(|a| vec![a])
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.accounts = self.mgr.summaries();
        let inbox = self.mgr.inbox();
        // Beeper bridges stay pinned whatever the rail filter says.
        let beeper: Vec<AccountId> =
            self.accounts.iter().filter(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id).collect();
        self.bridges = if self.demo { inbox.bridges(&inbox_accounts(inbox)) } else { inbox.bridges(&beeper) };
        let filter = match &self.server {
            Server::Home => InboxFilter { home: true, accounts: self.filter_accounts(), ..Default::default() },
            Server::Bridge(p) => InboxFilter { network: Some(p.clone()), ..Default::default() },
            Server::Space(k) => InboxFilter { space: Some(k.clone()), ..Default::default() },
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
            BackendEvent::Error { message, .. } => {
                self.toast = Some(message);
                cx.notify();
            }
        }
    }

    fn select_server(&mut self, server: Server, cx: &mut Context<Self>) {
        self.server = server;
        self.switcher_open = false;
        self.refresh(cx);
    }

    fn open_room(&mut self, key: RoomKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.room.as_ref() == Some(&key) {
            return;
        }
        let Some(summary) = self.mgr.inbox().get(&key) else { return };
        self.mgr.notifications().set_focused_room(Some(key.clone()));
        let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
        self.chat = Some(cx.new(|cx| ChatView::new(mgr, rt, summary, window, cx)));
        self.room = Some(key);
        cx.notify();
    }

    fn open_login(&mut self, reauth: Option<AccountId>, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher_open = false;
        let (mgr, rt) = (self.mgr.clone(), self.rt.clone());
        let view = cx.new(|cx| LoginView::new(mgr, rt, reauth, window, cx));
        let sub = cx.subscribe(&view, |this, _, ev: &LoginEvent, cx| {
            match ev {
                LoginEvent::Close => this.login = None,
                LoginEvent::SignedIn(id) => {
                    this.login = None;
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

    /// The rail's "+": create a room or space (inside the space being viewed, if any), or join one.
    fn open_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.switcher_open = false;
        let parent = match &self.server {
            Server::Space(k) => self.spaces.iter().find(|s| &s.key == k).map(|s| (k.clone(), s.name.clone())),
            _ => None,
        };
        let (mgr, rt, preferred) = (self.mgr.clone(), self.rt.clone(), self.rail_filter);
        let view = cx.new(|cx| CreateView::new(mgr, rt, preferred, parent, window, cx));
        let sub = cx.subscribe(&view, |this, _, ev: &CreateEvent, cx| {
            this.create = None;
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

    /// Emoji verification, either requested by us (`incoming == None`) or answering another
    /// device's request.
    fn start_verification(&mut self, account: AccountId, incoming: Option<(String, String)>) {
        let (mgr, tx) = (self.mgr.clone(), self.verify_tx.clone());
        let label = mgr.account(&account).map(|a| a.meta().label).unwrap_or_default();
        self.rt.spawn(async move {
            let Ok(a) = mgr.account(&account) else { return };
            let _ = tx.unbounded_send(VerifyMsg::Stage(label.clone(), VerifyStage::Waiting));
            let request = match incoming {
                Some((user, flow)) => a
                    .verification_request(&user, &flow)
                    .await
                    .ok_or_else(|| accord_core::Error::Other("request expired".into())),
                None => {
                    if a.wait_ready(Duration::from_secs(60)).await.is_err() {
                        return;
                    }
                    match a.encryption_status().await {
                        Ok(s) if s.device_verified => {
                            let _ = tx.unbounded_send(VerifyMsg::Stage(
                                label,
                                VerifyStage::Finished("This device is already verified.".into()),
                            ));
                            return;
                        }
                        _ => {}
                    }
                    a.request_self_verification().await
                }
            };
            let outcome = match request {
                Ok(r) => {
                    let ask = tx.clone();
                    a.run_verification(r, move |emojis| {
                        let ask = ask.clone();
                        async move {
                            let (otx, orx) = oneshot::channel();
                            let _ = ask.unbounded_send(VerifyMsg::Ask(emojis, otx));
                            orx.await.unwrap_or(false)
                        }
                    })
                    .await
                }
                Err(e) => Err(e),
            };
            let text = match outcome {
                Ok(VerificationOutcome::Verified) => "Verified. Encrypted history will unlock in a moment.".to_owned(),
                Ok(VerificationOutcome::Mismatch) => "Emojis didn't match, so verification was cancelled.".to_owned(),
                Ok(VerificationOutcome::Cancelled { reason }) => format!("Verification cancelled: {reason}"),
                Err(e) => format!("Verification failed: {e}"),
            };
            let _ = tx.unbounded_send(VerifyMsg::Stage(label, VerifyStage::Finished(text)));
        });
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

    /// A server-rail icon. Selected items with a themed colour take an M3 Expressive cookie
    /// shape; brand-coloured ones (networks) become a raised squircle.
    #[allow(clippy::too_many_arguments)]
    fn rail_button(
        &self,
        id: SharedString,
        label: SharedString,
        colors: (gpui::Rgba, gpui::Rgba),
        shape_role: Option<ColorRole>,
        selected: bool,
        owner: Option<u32>,
        badge: Option<(String, bool)>,
        content: AnyElement,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shape_id = SharedString::from(format!("{id}-shape"));
        let button = div()
            .id(id)
            .relative()
            .size_full()
            .text_color(colors.1)
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)));
        let button =
            match (selected, shape_role) {
                (true, Some(role)) => button
                    .child(div().absolute().inset_0().child(
                        MaterialShape::new(shape_id, ShapeKind::Cookie9Sided).color(role).size(48.).label(label),
                    ))
                    .child(div().relative().child(content)),
                _ => button
                    .rounded(px(if selected { 18. } else { 24. }))
                    .bg(colors.0)
                    .shadow(if selected { elevation::level2() } else { elevation::level1() })
                    .hover(|s| s.rounded(px(18.)).shadow(elevation::level2()))
                    .child(content),
            };
        div()
            .relative()
            .flex_none()
            .size(px(48.))
            .child(button)
            .when(selected, |d| {
                d.child(div().absolute().left(px(-14.)).top(px(8.)).w(px(4.)).h(px(32.)).rounded_r(px(4.)).bg(c(ON)))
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
            })
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    if self.server == Server::Home {
                        (c(PRIMARY), c(ON_PRIMARY_CONT))
                    } else {
                        (c(SURFACE_HIER), c(ON))
                    },
                    Some(PRIMARY_CONT),
                    self.server == Server::Home,
                    None,
                    (home_unread > 0).then(|| (home_unread.to_string(), false)),
                    icon("chat_bubble", 24., if self.server == Server::Home { ON_PRIMARY_CONT } else { ON })
                        .into_any_element(),
                    |this, _, cx| this.select_server(Server::Home, cx),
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
            // Pinned bridges: always shown, always in this spot, between two dividers.
            let mut tray = div().flex_none().flex().flex_col().items_center().gap(px(10.));
            for n in &self.bridges {
                let selected = self.server == Server::Bridge(n.protocol.clone());
                let (bg, fg) = if selected { network_accent(&n.protocol) } else { network_colors(&n.protocol) };
                let colors = (hex(bg), hex(fg));
                let proto = n.protocol.clone();
                tray = tray.child(self.rail_button(
                    format!("rail-bridge-{}", n.protocol).into(),
                    n.name.clone().into(),
                    colors,
                    None,
                    selected,
                    Some(beeper_color),
                    (n.unread_rooms > 0).then(|| (n.unread_rooms.to_string(), false)),
                    div().child(network_letter(&n.protocol, &n.name)).into_any_element(),
                    move |this, _, cx| this.select_server(Server::Bridge(proto.clone()), cx),
                    cx,
                ));
            }
            rail = rail.child(tray).child(div().w(px(32.)).h(px(2.)).rounded_full().bg(c(SELECTED)));
        }

        // Matrix spaces (narrowed by the switcher).
        for s in self.spaces.iter().filter(|s| self.rail_filter.is_none_or(|f| f == s.key.account)) {
            let selected = self.server == Server::Space(s.key.clone());
            let (bg, fg) = avatar_roles(s.key.room.as_str());
            let (bg, fg) = (c(bg), c(fg));
            let key = s.key.clone();
            rail = rail.child(self.rail_button(
                format!("rail-space-{}", s.key).into(),
                s.name.clone().into(),
                if selected { (bg, c(ColorRole::ON_SECONDARY_CONTAINER)) } else { (bg, fg) },
                Some(ColorRole::SECONDARY_CONTAINER),
                selected,
                account_color(s.key.account),
                None,
                div().child(initials(&s.name)).into_any_element(),
                move |this, _, cx| this.select_server(Server::Space(key.clone()), cx),
                cx,
            ));
        }

        rail.child(div().flex_1()).child(self.rail_button(
            "rail-add".into(),
            "Create or join a room".into(),
            (c(SURFACE_HI), c(PRIMARY)),
            None,
            false,
            None,
            None,
            icon("add", 24., PRIMARY).into_any_element(),
            |this, window, cx| this.open_create(window, cx),
            cx,
        ))
    }

    fn room_row(&self, r: &RoomSummary, corners: OuterCorners, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.room.as_ref() == Some(&r.key);
        let unread = r.has_unread();
        let key = r.key.clone();
        let account_color = self
            .accounts
            .iter()
            .find(|a| a.meta.id == r.key.account)
            .map(|a| hex(a.meta.color & 0xFFFFFF))
            .unwrap_or_else(|| c(OUTLINE));
        let _ = &account_color;
        let leading = if r.is_dm || r.bridge.is_some() || !r.merged_networks.is_empty() {
            ListLeading::Monogram(initials(&r.name))
        } else {
            ListLeading::Icon(sym("tag"))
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
            Some(format!("@{}", r.unread_mentions))
        } else if r.unread_notifications > 0 {
            Some(r.unread_notifications.to_string())
        } else {
            None
        };
        let _ = (unread, account_color);
        let mut item = ListItem::new(SharedString::from(format!("room-{}", r.key)), r.name.clone())
            .leading(leading)
            .density(ListDensity::Compact)
            .selected(selected)
            .segment(corners)
            .container(SURFACE_HI)
            .on_click(cx.listener(move |this, _, window, cx| this.open_room(key.clone(), window, cx)));
        if let Some(p) = preview {
            item = item.supporting(p);
        }
        if let Some(t) = trailing {
            item = item.trailing_text(t);
        }
        item
    }

    /// A titled M3 Expressive segmented group: rows 2 px apart, outer corners rounded.
    fn room_group(&self, title: &str, rooms: &[&RoomSummary], cx: &mut Context<Self>) -> gpui::Div {
        let n = rooms.len();
        div().flex().flex_col().when(n > 0, |d| {
            d.child(section_label(title.to_owned())).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(rooms.iter().enumerate().map(|(i, r)| self.room_row(r, list_corners(i, n), cx))),
            )
        })
    }

    fn render_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let (title, banner): (String, Option<(u32, u32, String)>) = match &self.server {
            Server::Home => ("Home".into(), None),
            Server::Bridge(p) => {
                let name =
                    self.bridges.iter().find(|n| &n.protocol == p).map(|n| n.name.clone()).unwrap_or_else(|| p.clone());
                let (bg, _) = network_accent(p);
                (name.clone(), Some((bg, 0x1A2E2A, "via Beeper · connected".into())))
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

        let mut list =
            div().id("room-list").flex_1().overflow_y_scroll().px(px(8.)).pb(px(8.)).flex().flex_col().gap(px(4.));
        match &self.server {
            Server::Home => {
                let (dms, rooms): (Vec<_>, Vec<_>) = self.rooms.iter().partition(|r| r.is_dm);
                let invites = self.rooms.iter().filter(|r| r.membership == accord_core::Membership::Invited).count();
                if invites > 0 {
                    list = list.child(section_label(format!("Invites · {invites}")));
                }
                list = list.child(self.room_group("Direct messages", &dms, cx));
                list = list.child(self.room_group("Rooms not in a space", &rooms, cx));
            }
            Server::Bridge(_) => {
                let pinned: Vec<&RoomSummary> = self.rooms.iter().filter(|r| r.is_favourite).collect();
                let groups: Vec<&RoomSummary> =
                    self.rooms.iter().filter(|r| !r.is_favourite && !r.is_dm && r.joined_members > 2).collect();
                let dms: Vec<&RoomSummary> =
                    self.rooms.iter().filter(|r| !r.is_favourite && (r.is_dm || r.joined_members <= 2)).collect();
                list = list
                    .child(self.room_group("Pinned", &pinned, cx))
                    .child(self.room_group("Groups", &groups, cx))
                    .child(self.room_group("Direct messages", &dms, cx));
            }
            Server::Space(_) => {
                let rooms: Vec<&RoomSummary> = self.rooms.iter().collect();
                list = list.child(self.room_group("Rooms", &rooms, cx));
            }
        }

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
                .child(div().text_size(px(20.)).font_weight(FontWeight::EXTRA_BOLD).child(title))
                .child(div().text_size(px(12.)).text_color(hex(0xE8E4F0)).child(sub))
                .into_any_element(),
        };

        div()
            .w(px(300.))
            .flex_none()
            .flex()
            .flex_col()
            .bg(c(SURFACE))
            .my(px(8.))
            .mr(px(8.))
            .rounded(px(28.))
            .shadow(elevation::level1())
            .overflow_hidden()
            .child(header)
            .child(list)
            .child(self.render_user_panel(cx))
    }

    /// Discord-style user panel on a raised Material surface: avatar with presence, name and
    /// status, unread on the other accounts, Do-not-disturb and the account switcher.
    fn render_user_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = || {
            div()
                .m(px(8.))
                .p(px(6.))
                .rounded(px(24.))
                .bg(c(SURFACE_HI))
                .shadow(elevation::level2())
                .flex()
                .items_center()
                .gap(px(4.))
        };
        let Some(acc) = self.panel_account().cloned() else {
            return shell()
                .justify_center()
                .child(
                    MaterialButton::new("user-panel-add")
                        .variant(ButtonVariant::Tonal)
                        .icon(sym("person_add"))
                        .child("Add an account")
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
        let open = self.switcher_open;

        shell()
            .child(
                div()
                    .id("user-panel")
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(4.))
                    .rounded(px(20.))
                    .cursor_pointer()
                    .when(open, |d| d.bg(c(SURFACE_HIER)))
                    .hover(|s| s.bg(c(SURFACE_HIER)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.switcher_open = !this.switcher_open;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(Avatar::new("user-avatar", name.clone()).monogram(initials(&name)).size(40.))
                            .child(
                                div()
                                    .absolute()
                                    .right(px(-1.))
                                    .bottom(px(-1.))
                                    .size(px(14.))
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
                            .child(typo(div().truncate(), TypeRole::TitleSmall).child(name))
                            .child(
                                typo(div().truncate(), TypeRole::BodySmall)
                                    .text_color(c(if syncing { ON_VAR } else { status_color }))
                                    .child(if syncing { acc.meta.user_id.clone() } else { status_text.to_owned() }),
                            ),
                    )
                    .children(others.into_iter().map(|(text, mention)| count_pill(text, mention))),
            )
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
                IconButton::new(
                    "switch-accounts",
                    sym(if open { "expand_more" } else { "expand_less" }),
                    "Switch accounts",
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.switcher_open = !this.switcher_open;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn render_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut items = div().flex().flex_col().gap(px(2.)).rounded(px(20.)).overflow_hidden();
        items = items.child(
            ListItem::new("sw-all", "All accounts")
                .supporting("Spaces from every account")
                .leading(ListLeading::Radio(self.rail_filter.is_none()))
                .container(SURFACE_HI)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.rail_filter = None;
                    this.switcher_open = false;
                    this.refresh(cx);
                })),
        );
        for a in &self.accounts {
            let id = a.meta.id;
            let needs = matches!(a.state, AccountState::NeedsReauth { .. });
            let u = self.totals.per_account.get(&id).copied().unwrap_or_default();
            let mut item = ListItem::new(SharedString::from(format!("sw-{id}")), a.meta.label.clone())
                .supporting(a.meta.user_id.clone())
                .leading(ListLeading::Radio(self.rail_filter == Some(id)))
                .container(SURFACE_HI)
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
            items = items.child(item);
        }

        let verify_target = self.panel_account().map(|a| a.meta.id);
        let mut actions = div().flex().flex_col().gap(px(2.)).rounded(px(20.)).overflow_hidden().child(
            ListItem::new("sw-add", "Add account")
                .leading(ListLeading::Icon(sym("person_add")))
                .container(SURFACE_HI)
                .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx))),
        );
        if let Some(id) = verify_target {
            actions = actions.child(
                ListItem::new("sw-verify", "Verify this device")
                    .leading(ListLeading::Icon(sym("verified_user")))
                    .container(SURFACE_HI)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.switcher_open = false;
                        this.start_verification(id, None);
                        cx.notify();
                    })),
            );
        }

        div()
            .absolute()
            .left(px(84.))
            .bottom(px(90.))
            .w(px(340.))
            .p(px(8.))
            .rounded(px(28.))
            .bg(c(ColorRole::SURFACE_CONTAINER))
            .shadow(elevation::level3())
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(section_label("Rail shows"))
            .child(items)
            .when(self.accounts.iter().any(|a| a.meta.kind == AccountKind::Beeper), |d| {
                d.child(
                    typo(
                        div().flex().items_center().gap(px(8.)).px(px(16.)).text_color(c(ON_VAR)),
                        TypeRole::BodySmall,
                    )
                    .child("Beeper bridges stay in the rail in every view"),
                )
            })
            .child(MaterialDivider::new("sw-div"))
            .child(actions)
    }

    fn render_verify(&self, v: &VerifyPrompt, cx: &mut Context<Self>) -> impl IntoElement {
        let mut dialog = MaterialDialog::new("verify-dialog").modal(true).icon(sym("verified_user"));
        dialog = match &v.stage {
            VerifyStage::Waiting => dialog
                .width(560.)
                .headline(format!("Verify this device · {}", v.label))
                .supporting_text("Accept the request on another signed-in device, such as your phone.")
                .content(
                    div().flex().justify_center().py(px(8.)).child(LoadingIndicator::new("verify-wait", "Waiting")),
                ),
            VerifyStage::Compare(emojis) => dialog
                .width(820.)
                .headline("Compare emojis")
                .supporting_text("Your other device should show the same seven, in the same order.")
                .content(div().flex().gap(px(8.)).children(emojis.iter().map(|e| {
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
                        .child("They don't match")
                        .on_click(cx.listener(|this, _, _, cx| this.answer_verify(false, cx))),
                )
                .action(
                    MaterialButton::new("v-yes")
                        .variant(ButtonVariant::Filled)
                        .child("They match")
                        .on_click(cx.listener(|this, _, _, cx| this.answer_verify(true, cx))),
                ),
            VerifyStage::Finished(text) => {
                dialog.width(480.).headline("Device verification").supporting_text(text.clone()).action(
                    MaterialButton::new("v-close").variant(ButtonVariant::Filled).child("Done").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.verify = None;
                            cx.notify();
                        },
                    )),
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
            v.stage = VerifyStage::Waiting;
        }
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
            .bg(c(BG))
            .child(icon("forum", 64., OUTLINE))
            .child(typo(div(), TypeRole::HeadlineSmall).child(if no_accounts {
                "Welcome to Accord"
            } else {
                "Pick a conversation"
            }))
            .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyLarge).child(if no_accounts {
                "Add your Beeper and Matrix accounts. They all stay signed in at once."
            } else {
                "Your chats from every account, in one place."
            }))
            .when(no_accounts, |d| {
                d.child(
                    ExtendedFab::new("welcome-add", sym("person_add"), "Add account")
                        .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx))),
                )
            })
    }
}

/// The conversation pane: a floating, rounded, raised card.
fn card() -> gpui::Div {
    div().flex_1().min_w(px(0.)).my(px(8.)).mr(px(8.)).rounded(px(28.)).overflow_hidden().shadow(elevation::level1())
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
        let main = match &self.chat {
            Some(chat) => card().child(chat.clone()).into_any_element(),
            None => card().child(self.render_empty_main(cx)).into_any_element(),
        };
        let scrim = || div().absolute().inset_0().bg(gpui::rgba(0x05060999)).flex().items_center().justify_center();

        div()
            .size_full()
            .relative()
            .flex()
            .bg(c(RAIL))
            .text_color(c(ON))
            .child(self.render_rail(cx))
            .child(self.render_panel(window, cx))
            .child(main)
            .when(self.switcher_open, |d| d.child(self.render_switcher(cx)))
            .when_some(self.login.as_ref().map(|(v, _)| v.clone()), |d, v| d.child(scrim().child(v)))
            .when_some(self.create.as_ref().map(|(v, _)| v.clone()), |d, v| d.child(scrim().child(v)))
            .when_some(self.verify.as_ref(), |d, v| d.child(scrim().child(self.render_verify(v, cx))))
            .when_some(self.toast.clone(), |d, t| {
                let this = cx.entity().downgrade();
                d.child(
                    Snackbar::new("toast", t)
                        .open(true)
                        .position(SnackbarPosition::End)
                        .close(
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
                )
            })
    }
}
