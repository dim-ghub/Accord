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

use crate::{
    bridge::on_backend,
    chat::ChatView,
    login::{LoginEvent, LoginView},
    theme::*,
};

#[derive(Clone, PartialEq)]
enum Server {
    Home,
    /// Beeper's own rooms (Note to self, Reminders, Bookmarks, …).
    Beeper,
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
            Server::Beeper => InboxFilter { beeper_system: true, ..Default::default() },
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
            Server::Bridge(_) | Server::Beeper => {
                self.accounts.iter().find(|a| a.meta.kind == AccountKind::Beeper).map(|a| a.meta.id)
            }
            Server::Home => None,
        });
        id.and_then(|id| self.accounts.iter().find(|a| a.meta.id == id)).or(self.accounts.first())
    }

    // ---- rendering ---------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn rail_button(
        &self,
        id: SharedString,
        label: SharedString,
        colors: (u32, u32),
        selected: bool,
        owner: Option<u32>,
        badge: Option<(String, bool)>,
        content: AnyElement,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let _ = label;
        div()
            .relative()
            .flex_none()
            .size(px(48.))
            .child(
                div()
                    .id(id)
                    .size_full()
                    .rounded(px(if selected { 16. } else { 24. }))
                    .bg(c(colors.0))
                    .text_color(c(colors.1))
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(15.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.rounded(px(16.)))
                    .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
                    .child(content),
            )
            .when(selected, |d| {
                d.child(div().absolute().left(px(-14.)).top(px(6.)).w(px(4.)).h(px(36.)).rounded_r(px(4.)).bg(c(ON)))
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
                        .border_color(c(SURFACE))
                        .bg(c(col)),
                )
            })
            .when_some(badge, |d, (text, mention)| {
                d.child(div().absolute().right(px(-6.)).bottom(px(-4.)).child(count_pill(text, mention)))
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
                    if self.server == Server::Home { (PRIMARY, ON_PRIMARY) } else { (SURFACE_HIER, ON) },
                    self.server == Server::Home,
                    None,
                    (home_unread > 0).then(|| (home_unread.to_string(), false)),
                    icon("message-circle", 24., if self.server == Server::Home { ON_PRIMARY } else { ON })
                        .into_any_element(),
                    |this, _, cx| this.select_server(Server::Home, cx),
                    cx,
                ),
            )
            .child(div().w(px(32.)).h(px(2.)).rounded_full().bg(c(SELECTED)));

        // Pinned Beeper tray: Beeper's own rooms, then every bridge.
        let has_beeper = self.demo || self.accounts.iter().any(|a| a.meta.kind == AccountKind::Beeper);
        if has_beeper || !self.bridges.is_empty() {
            let beeper_color = self
                .accounts
                .iter()
                .find(|a| a.meta.kind == AccountKind::Beeper)
                .map(|a| a.meta.color & 0xFFFFFF)
                .unwrap_or(0x9C8CFF);
            let mut tray = div()
                .w(px(62.))
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .pt(px(8.))
                .pb(px(14.))
                .rounded(px(31.))
                .bg(c(SURFACE))
                .border_1()
                .border_color(c(0x2A2350))
                .child(icon("pin", 14., beeper_color));
            let system_unread = self
                .mgr
                .inbox()
                .snapshot(&InboxFilter { beeper_system: true, unread_only: true, ..Default::default() })
                .len();
            let selected = self.server == Server::Beeper;
            tray = tray.child(self.rail_button(
                "rail-beeper".into(),
                "Beeper".into(),
                if selected { (beeper_color, 0x1A1240) } else { (0x2A2350, 0xCFC6FF) },
                selected,
                None,
                (system_unread > 0).then(|| (system_unread.to_string(), false)),
                div().child("B").into_any_element(),
                |this, _, cx| this.select_server(Server::Beeper, cx),
                cx,
            ));
            for n in &self.bridges {
                let selected = self.server == Server::Bridge(n.protocol.clone());
                let colors = if selected { network_accent(&n.protocol) } else { network_colors(&n.protocol) };
                let proto = n.protocol.clone();
                tray = tray.child(self.rail_button(
                    format!("rail-bridge-{}", n.protocol).into(),
                    n.name.clone().into(),
                    colors,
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
            let (bg, fg) = avatar_colors(s.key.room.as_str());
            let key = s.key.clone();
            rail = rail.child(self.rail_button(
                format!("rail-space-{}", s.key).into(),
                s.name.clone().into(),
                if selected { (fg, bg) } else { (bg, fg) },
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
            "Add".into(),
            (SURFACE, OK),
            false,
            None,
            None,
            icon("plus", 22., OK).into_any_element(),
            |this, window, cx| this.open_login(None, window, cx),
            cx,
        ))
    }

    fn room_row(&self, r: &RoomSummary, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.room.as_ref() == Some(&r.key);
        let unread = r.has_unread();
        let key = r.key.clone();
        let account_color = self
            .accounts
            .iter()
            .find(|a| a.meta.id == r.key.account)
            .map(|a| a.meta.color & 0xFFFFFF)
            .unwrap_or(OUTLINE);
        let leading = if !r.merged_networks.is_empty() {
            // One person across several networks: avatar with a badge per network.
            let mut badges = div().absolute().right(px(-6.)).bottom(px(-4.)).flex();
            for b in r.merged_networks.iter().take(3) {
                let (bg, fg) = network_accent(&b.protocol);
                badges = badges.child(
                    div()
                        .size(px(14.))
                        .ml(px(-4.))
                        .rounded_full()
                        .border_2()
                        .border_color(c(SURFACE))
                        .bg(c(bg))
                        .text_color(c(fg))
                        .text_size(px(7.))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(network_letter(&b.protocol, &b.network_name)),
                );
            }
            div()
                .relative()
                .flex_none()
                .child(avatar(r.key.room.as_str(), &r.name, 32.))
                .child(badges)
                .into_any_element()
        } else if r.is_dm || r.bridge.is_some() || r.is_beeper_system {
            avatar(r.key.room.as_str(), &r.name, 32.).into_any_element()
        } else {
            div()
                .w(px(32.))
                .flex_none()
                .text_center()
                .text_size(px(20.))
                .text_color(c(ON_MUTED))
                .child("#")
                .into_any_element()
        };
        div()
            .id(SharedString::from(format!("room-{}", r.key)))
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(44.))
            .px(px(10.))
            .rounded(px(22.))
            .cursor_pointer()
            .text_size(px(15.))
            .text_color(c(if selected {
                ON_PRIMARY_CONT
            } else if unread {
                ON
            } else {
                ON_VAR
            }))
            .when(selected, |d| d.bg(c(PRIMARY_CONT)))
            .when(!selected, |d| d.hover(|s| s.bg(c(SELECTED))))
            .when(unread || selected, |d| d.font_weight(FontWeight::BOLD))
            .on_click(cx.listener(move |this, _, window, cx| this.open_room(key.clone(), window, cx)))
            .child(leading)
            .child(div().flex_1().min_w(px(0.)).truncate().child(r.name.clone()))
            .when(self.rail_filter.is_none() && self.accounts.len() > 1, |d| {
                d.child(div().size(px(8.)).rounded_full().bg(c(account_color)))
            })
            .when(r.unread_mentions > 0, |d| d.child(count_pill(format!("@{}", r.unread_mentions), true)))
            .when(r.unread_mentions == 0 && r.unread_notifications > 0, |d| {
                d.child(count_pill(r.unread_notifications.to_string(), false))
            })
    }

    fn render_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let (title, banner): (String, Option<(u32, u32, String)>) = match &self.server {
            Server::Home => ("Home".into(), None),
            Server::Beeper => ("Beeper".into(), None),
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

        let mut list = div().id("room-list").flex_1().overflow_y_scroll().px(px(8.)).flex().flex_col();
        match &self.server {
            Server::Home => {
                let (dms, rooms): (Vec<_>, Vec<_>) = self.rooms.iter().partition(|r| r.is_dm);
                let invites = self.rooms.iter().filter(|r| r.membership == accord_core::Membership::Invited).count();
                if invites > 0 {
                    list = list.child(section_label(format!("Invites · {invites}")));
                }
                list = list.child(section_label("Direct messages"));
                for r in &dms {
                    list = list.child(self.room_row(r, cx));
                }
                list = list.child(section_label("Rooms not in a space"));
                for r in &rooms {
                    list = list.child(self.room_row(r, cx));
                }
            }
            Server::Beeper => {
                let mut rooms: Vec<&RoomSummary> = self.rooms.iter().collect();
                // Note to self first, like Beeper.
                rooms.sort_by_key(|r| !r.name.to_lowercase().contains("note to self"));
                list = list.child(section_label("From Beeper"));
                for r in rooms {
                    list = list.child(self.room_row(r, cx));
                }
            }
            Server::Bridge(_) => {
                let pinned: Vec<_> = self.rooms.iter().filter(|r| r.is_favourite).collect();
                if !pinned.is_empty() {
                    list = list.child(section_label("Pinned"));
                    for r in pinned {
                        list = list.child(self.room_row(r, cx));
                    }
                }
                list = list.child(section_label("Groups"));
                for r in self.rooms.iter().filter(|r| !r.is_favourite && !r.is_dm && r.joined_members > 2) {
                    list = list.child(self.room_row(r, cx));
                }
                list = list.child(section_label("Direct messages"));
                for r in self.rooms.iter().filter(|r| !r.is_favourite && (r.is_dm || r.joined_members <= 2)) {
                    list = list.child(self.room_row(r, cx));
                }
            }
            Server::Space(_) => {
                list = list.child(section_label("Rooms"));
                for r in &self.rooms {
                    list = list.child(self.room_row(r, cx));
                }
            }
        }

        let header = match banner {
            None => div()
                .px(px(18.))
                .pt(px(18.))
                .pb(px(6.))
                .text_size(px(22.))
                .font_weight(FontWeight::EXTRA_BOLD)
                .child(title)
                .into_any_element(),
            Some((a, _b, sub)) => div()
                .m(px(8.))
                .h(px(104.))
                .rounded(px(22.))
                .bg(c(a).opacity(0.32))
                .px(px(16.))
                .py(px(14.))
                .flex()
                .flex_col()
                .justify_end()
                .child(div().text_size(px(20.)).font_weight(FontWeight::EXTRA_BOLD).child(title))
                .child(div().text_size(px(12.)).text_color(c(0xE8E4F0)).child(sub))
                .into_any_element(),
        };

        div()
            .w(px(300.))
            .flex_none()
            .flex()
            .flex_col()
            .bg(c(SURFACE))
            .rounded_tl(px(28.))
            .mt(px(8.))
            .child(header)
            .child(list)
            .child(self.render_user_panel(cx))
    }

    fn render_user_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(acc) = self.panel_account().cloned() else {
            return div()
                .id("user-panel-empty")
                .m(px(8.))
                .p(px(14.))
                .rounded(px(22.))
                .bg(c(BG))
                .cursor_pointer()
                .text_color(c(OK))
                .font_weight(FontWeight::BOLD)
                .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx)))
                .child("+ Add an account")
                .into_any_element();
        };
        let color = acc.meta.color & 0xFFFFFF;
        let (status_color, status_text) = match &acc.state {
            AccountState::Syncing => (OK, "Online"),
            AccountState::Initialising => (ON_MUTED, "Connecting…"),
            AccountState::Offline => (WARN, "Offline"),
            AccountState::NeedsReauth { .. } => (DANGER, "Sign in again"),
            AccountState::Disabled => (ON_MUTED, "Paused"),
            AccountState::Error(_) => (DANGER, "Error"),
        };
        // Unread on *other* accounts.
        let others: Vec<(u32, String, bool)> = self
            .accounts
            .iter()
            .filter(|a| a.meta.id != acc.meta.id)
            .filter_map(|a| {
                let u = self.totals.per_account.get(&a.meta.id)?;
                let letter = a.meta.label.chars().next().unwrap_or('?');
                if u.mentions > 0 {
                    Some((a.meta.color & 0xFFFFFF, format!("{letter} @{}", u.mentions), true))
                } else if u.rooms > 0 {
                    Some((a.meta.color & 0xFFFFFF, format!("{letter} {}", u.rooms), false))
                } else {
                    None
                }
            })
            .collect();
        let name = acc.display_name.clone().unwrap_or_else(|| acc.meta.label.clone());
        let dnd = self.mgr.notifications().do_not_disturb();

        div()
            .m(px(8.))
            .p(px(8.))
            .rounded(px(22.))
            .bg(c(if self.switcher_open { SELECTED } else { BG }))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .id("user-panel")
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(4.))
                    .rounded(px(18.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(SURFACE_HIER)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.switcher_open = !this.switcher_open;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .relative()
                            .child(avatar(&acc.meta.user_id, &name, 36.).border_2().border_color(c(color)))
                            .child(
                                div()
                                    .absolute()
                                    .right(px(-2.))
                                    .bottom(px(-2.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(c(BG))
                                    .bg(c(status_color)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.))
                            .flex_1()
                            .child(div().text_size(px(14.)).font_weight(FontWeight::EXTRA_BOLD).truncate().child(name))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(c(if matches!(acc.state, AccountState::Syncing) {
                                        ON_VAR
                                    } else {
                                        status_color
                                    }))
                                    .truncate()
                                    .child(if matches!(acc.state, AccountState::Syncing) {
                                        acc.meta.user_id.clone()
                                    } else {
                                        status_text.to_owned()
                                    }),
                            ),
                    )
                    .children(others.into_iter().map(|(col, text, mention)| {
                        div()
                            .flex_none()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .text_size(px(11.))
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .bg(c(if mention { DANGER } else { SURFACE_HIER }))
                            .text_color(c(if mention { ON_DANGER } else { col }))
                            .child(text)
                    })),
            )
            .child(
                div()
                    .id("dnd")
                    .size(px(36.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(c(SURFACE_HIER)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let n = this.mgr.notifications();
                        n.set_do_not_disturb(!n.do_not_disturb());
                        this.toast = Some(if n.do_not_disturb() {
                            "Do not disturb is on".into()
                        } else {
                            "Notifications are on".into()
                        });
                        cx.notify();
                    }))
                    .child(icon(if dnd { "bell-off" } else { "bell" }, 20., if dnd { WARN } else { ON_VAR })),
            )
            .into_any_element()
    }

    fn render_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let row = |id: SharedString,
                   selected: bool,
                   lead: AnyElement,
                   title: String,
                   sub: String,
                   trailing: Option<AnyElement>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(12.))
                .p(px(10.))
                .rounded(px(18.))
                .cursor_pointer()
                .when(selected, |d| d.bg(c(0x2A2546)))
                .hover(|s| s.bg(c(SELECTED)))
                .child(
                    div()
                        .size(px(20.))
                        .rounded_full()
                        .border_2()
                        .border_color(c(if selected { PRIMARY } else { ON_MUTED }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(selected, |d| d.child(div().size(px(10.)).rounded_full().bg(c(PRIMARY)))),
                )
                .child(lead)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(div().font_weight(FontWeight::BOLD).child(title))
                        .child(div().text_size(px(12.)).text_color(c(ON_VAR)).child(sub)),
                )
                .children(trailing)
        };

        let mut pop = div()
            .absolute()
            .left(px(84.))
            .bottom(px(90.))
            .w(px(330.))
            .p(px(10.))
            .rounded(px(28.))
            .bg(c(SURFACE_HI))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .px(px(12.))
                    .pt(px(8.))
                    .pb(px(4.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(c(ON_MUTED))
                    .child("RAIL SHOWS"),
            )
            .child(
                row(
                    "sw-all".into(),
                    self.rail_filter.is_none(),
                    div().into_any_element(),
                    "All accounts".into(),
                    "Spaces from every account".into(),
                    None,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.rail_filter = None;
                    this.switcher_open = false;
                    this.refresh(cx);
                })),
            );
        for a in &self.accounts {
            let id = a.meta.id;
            let color = a.meta.color & 0xFFFFFF;
            let u = self.totals.per_account.get(&id).copied().unwrap_or_default();
            let trailing = if matches!(a.state, AccountState::NeedsReauth { .. }) {
                Some(
                    div()
                        .text_size(px(12.))
                        .text_color(c(DANGER))
                        .font_weight(FontWeight::BOLD)
                        .child("Sign in")
                        .into_any_element(),
                )
            } else if u.mentions > 0 {
                Some(count_pill(format!("@{}", u.mentions), true).into_any_element())
            } else if u.rooms > 0 {
                Some(count_pill(u.rooms.to_string(), false).into_any_element())
            } else {
                None
            };
            let needs = matches!(a.state, AccountState::NeedsReauth { .. });
            pop = pop.child(
                row(
                    format!("sw-{id}").into(),
                    self.rail_filter == Some(id),
                    avatar(&a.meta.user_id, &a.meta.label, 36.).border_2().border_color(c(color)).into_any_element(),
                    a.meta.label.clone(),
                    a.meta.user_id.clone(),
                    trailing,
                )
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
                })),
            );
        }
        if self.accounts.iter().any(|a| a.meta.kind == AccountKind::Beeper) {
            pop = pop.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(c(ON_VAR))
                    .child(icon("pin", 14., 0x9C8CFF))
                    .child("Beeper bridges stay pinned in every view"),
            );
        }
        let verify_target = self.panel_account().map(|a| a.meta.id);
        pop.child(div().h(px(1.)).mx(px(8.)).my(px(6.)).bg(c(OUTLINE)))
            .child(
                div()
                    .id("sw-add")
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .p(px(10.))
                    .rounded(px(18.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(SELECTED)))
                    .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx)))
                    .child(icon("plus", 20., OK))
                    .child("Add account"),
            )
            .when_some(verify_target, |d, id| {
                d.child(
                    div()
                        .id("sw-verify")
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .p(px(10.))
                        .rounded(px(18.))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(SELECTED)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.switcher_open = false;
                            this.start_verification(id, None);
                            cx.notify();
                        }))
                        .child(icon("shield-check", 20., ON_VAR))
                        .child("Verify this device"),
                )
            })
    }

    fn render_verify(&self, v: &VerifyPrompt, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card =
            div().w(px(860.)).p(px(40.)).rounded(px(36.)).bg(c(SURFACE)).flex().flex_col().items_center().gap(px(22.));
        match &v.stage {
            VerifyStage::Waiting => {
                card = card
                    .child(
                        div()
                            .text_size(px(28.))
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .child(format!("Verify this device · {}", v.label)),
                    )
                    .child(
                        div()
                            .text_color(c(ON_VAR))
                            .child("Accept the request on another signed-in device (e.g. your phone)…"),
                    );
            }
            VerifyStage::Compare(emojis) => {
                card = card
                    .child(div().text_size(px(30.)).font_weight(FontWeight::EXTRA_BOLD).child("Compare emojis"))
                    .child(
                        div()
                            .text_color(c(ON_VAR))
                            .child("Your other device should show the same seven, in the same order."),
                    )
                    .child(div().flex().gap(px(10.)).children(emojis.iter().map(|e| {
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
                            .child(div().text_size(px(13.)).text_color(c(0xC9CED8)).child(e.description.clone()))
                    })))
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(
                                div()
                                    .id("v-no")
                                    .h(px(56.))
                                    .px(px(26.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(c(0x6B2E2A))
                                    .text_color(c(0xFFB4A9))
                                    .font_weight(FontWeight::BOLD)
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.answer_verify(false, cx)))
                                    .child("They don't match"),
                            )
                            .child(
                                div()
                                    .id("v-yes")
                                    .h(px(56.))
                                    .px(px(30.))
                                    .rounded(px(20.))
                                    .bg(c(PRIMARY))
                                    .text_color(c(ON_PRIMARY))
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.answer_verify(true, cx)))
                                    .child("They match"),
                            ),
                    );
            }
            VerifyStage::Finished(text) => {
                card = card.child(div().text_size(px(18.)).child(text.clone())).child(
                    div()
                        .id("v-close")
                        .h(px(52.))
                        .px(px(28.))
                        .rounded(px(18.))
                        .bg(c(PRIMARY))
                        .text_color(c(ON_PRIMARY))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.verify = None;
                            cx.notify();
                        }))
                        .child("Done"),
                );
            }
        }
        card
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
            .child(icon("messages-square", 56., OUTLINE))
            .child(div().text_size(px(22.)).font_weight(FontWeight::EXTRA_BOLD).child(if no_accounts {
                "Welcome to Accord"
            } else {
                "Pick a conversation"
            }))
            .child(div().text_color(c(ON_VAR)).child(if no_accounts {
                "Add your Beeper and Matrix accounts. They all stay signed in at once."
            } else {
                "Your chats from every account, in one place."
            }))
            .when(no_accounts, |d| {
                d.child(
                    div()
                        .id("welcome-add")
                        .mt(px(8.))
                        .h(px(56.))
                        .px(px(28.))
                        .rounded(px(18.))
                        .bg(c(PRIMARY))
                        .text_color(c(ON_PRIMARY))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| this.open_login(None, window, cx)))
                        .child("Add account"),
                )
            })
    }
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
            Some(chat) => div().flex_1().min_w(px(0.)).mt(px(8.)).child(chat.clone()).into_any_element(),
            None => div().flex_1().min_w(px(0.)).mt(px(8.)).child(self.render_empty_main(cx)).into_any_element(),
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
            .when_some(self.verify.as_ref(), |d, v| d.child(scrim().child(self.render_verify(v, cx))))
            .when_some(self.toast.clone(), |d, t| {
                d.child(
                    div()
                        .id("toast")
                        .absolute()
                        .bottom(px(24.))
                        .right(px(24.))
                        .max_w(px(420.))
                        .px(px(18.))
                        .py(px(14.))
                        .rounded(px(18.))
                        .bg(c(SURFACE_HIER))
                        .shadow_lg()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toast = None;
                            cx.notify();
                        }))
                        .child(t),
                )
            })
    }
}
