//! The rail's "+" dialog: create a room, create a space, or join one by address. Accounts are
//! added from the user panel, not here.

use std::sync::Arc;

use accord_core::{AccountId, AccountManager, AccountState, AccountSummary, RoomKey};
use futures::{channel::mpsc, StreamExt};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, SharedString, Window};
use gpui_kit::component::input::InputState;
use gpui_kit_material::{prelude::*, tokens::typography::TypeRole};
use tokio::runtime::Handle;

use crate::theme::*;

pub enum CreateEvent {
    Close,
    /// A room or space now exists (or was joined) on this account.
    Done {
        key: RoomKey,
        space: bool,
    },
    /// Sign in to a network through the Beeper bridge for this protocol.
    Connect(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Menu,
    Room,
    Space,
    Join,
    Dm,
    Explore,
    Connect,
}

enum Msg {
    Error(String),
    Done(RoomKey, bool),
    /// Search results for query number `.0`.
    Results(u64, Vec<accord_core::UserSearchResult>),
    /// Directory results for query number `.0`.
    Rooms(u64, Vec<accord_core::PublicRoom>),
    /// A knock was sent.
    Knocked,
    /// What the address points at.
    Preview(Option<accord_core::PublicRoom>),
}

pub struct CreateView {
    mgr: Arc<AccountManager>,
    rt: Handle,
    mode: Mode,
    working: bool,
    error: Option<String>,
    accounts: Vec<AccountSummary>,
    account: Option<AccountId>,
    /// The space being viewed, if any: new rooms and spaces can go inside it.
    parent: Option<(RoomKey, String)>,
    in_parent: bool,
    encrypted: bool,
    name: Entity<InputState>,
    topic: Entity<InputState>,
    address: Entity<InputState>,
    people: Entity<InputState>,
    results: Vec<accord_core::UserSearchResult>,
    directory: Entity<InputState>,
    directory_server: Entity<InputState>,
    rooms: Vec<accord_core::PublicRoom>,
    rooms_loading: bool,
    search_gen: u64,
    notice: Option<String>,
    /// The room the Join address points at, once previewed.
    preview: Option<accord_core::PublicRoom>,
    tx: mpsc::UnboundedSender<Msg>,
    /// False while the dialog plays its close motion.
    open: bool,
}

impl EventEmitter<CreateEvent> for CreateView {}

impl CreateView {
    pub fn new(
        mgr: Arc<AccountManager>,
        rt: Handle,
        preferred: Option<AccountId>,
        parent: Option<(RoomKey, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    match msg {
                        Msg::Error(e) => {
                            this.working = false;
                            this.error = Some(e)
                        }
                        Msg::Done(key, space) => {
                            this.working = false;
                            cx.emit(CreateEvent::Done { key, space })
                        }
                        Msg::Results(generation, results) => {
                            if generation == this.search_gen {
                                this.results = results;
                            }
                        }
                        Msg::Rooms(generation, rooms) => {
                            if generation == this.search_gen {
                                this.rooms = rooms;
                                this.rooms_loading = false;
                            }
                        }
                        Msg::Preview(p) => {
                            this.working = false;
                            if p.is_none() {
                                this.error =
                                    Some("No preview: the room may be private, or the address is wrong.".into());
                            }
                            this.preview = p;
                        }
                        Msg::Knocked => {
                            this.working = false;
                            this.error = None;
                            this.notice = Some("Request sent. You'll be let in when someone accepts it.".into());
                        }
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let accounts: Vec<AccountSummary> = mgr
            .summaries()
            .into_iter()
            .filter(|a| !matches!(a.state, AccountState::NeedsReauth { .. } | AccountState::Disabled))
            .collect();
        let account = parent
            .as_ref()
            .map(|(k, _)| k.account)
            .or(preferred.filter(|p| accounts.iter().any(|a| a.meta.id == *p)))
            .or_else(|| {
                accounts.iter().find(|a| !accord_core::beeper::is_beeper_user(&a.meta.user_id)).map(|a| a.meta.id)
            })
            .or_else(|| accounts.first().map(|a| a.meta.id));
        // Search the directory as the person types (debounced).
        let people = cx.new(|cx| InputState::new(window, cx));
        let directory = cx.new(|cx| InputState::new(window, cx));
        let directory_server = cx.new(|cx| InputState::new(window, cx));
        for input in [&directory, &directory_server] {
            cx.subscribe(input, |this: &mut Self, _, ev: &gpui_kit::component::input::InputEvent, cx| {
                if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                    this.search_directory(cx);
                }
            })
            .detach();
        }
        cx.subscribe(&people, |this: &mut Self, _, ev: &gpui_kit::component::input::InputEvent, cx| {
            if matches!(ev, gpui_kit::component::input::InputEvent::Change) {
                this.search(cx);
            }
        })
        .detach();
        Self {
            mgr,
            rt,
            mode: Mode::Menu,
            working: false,
            error: None,
            accounts,
            account,
            in_parent: parent.is_some(),
            parent,
            encrypted: true,
            name: cx.new(|cx| InputState::new(window, cx)),
            topic: cx.new(|cx| InputState::new(window, cx)),
            address: cx.new(|cx| InputState::new(window, cx)),
            people,
            results: Vec::new(),
            directory,
            directory_server,
            rooms: Vec::new(),
            rooms_loading: false,
            notice: None,
            preview: None,
            search_gen: 0,
            tx,
            open: true,
        }
    }

    /// Open straight on "Join" with a link or address filled in.
    pub fn prefill_join(&mut self, address: String, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |s, cx| s.set_value(address, window, cx));
        self.set_mode(Mode::Join, cx);
    }

    /// Open straight on "Start a conversation" with someone filled in.
    pub fn prefill_dm(&mut self, user: String, window: &mut Window, cx: &mut Context<Self>) {
        self.people.update(cx, |s, cx| s.set_value(user, window, cx));
        self.set_mode(Mode::Dm, cx);
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.error = None;
        self.notice = None;
        if mode == Mode::Explore && self.rooms.is_empty() {
            self.search_directory(cx);
        }
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let Some(account_id) = self.account else {
            self.error = Some("Add an account first".into());
            cx.notify();
            return;
        };
        let account = match self.mgr.account(&account_id) {
            Ok(a) => a,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        let name = self.name.read(cx).value().to_string();
        let topic = self.topic.read(cx).value().to_string();
        let address = self.address.read(cx).value().trim().to_owned();
        let people = self.people.read(cx).value().trim().to_owned();
        if mode_is_dm(self.mode) && !people.starts_with('@') && !people.contains("matrix.to") {
            self.error = Some("Pick someone from the list, or type their full ID (@name:server)".into());
            cx.notify();
            return;
        }
        let parent = self
            .parent
            .as_ref()
            .filter(|(k, _)| self.in_parent && k.account == account_id)
            .map(|(k, _)| k.room.clone());
        let (mode, encrypted, tx) = (self.mode, self.encrypted, self.tx.clone());
        if mode == Mode::Join && address.is_empty() {
            self.error = Some("Enter a room address, like #room:matrix.org".into());
            cx.notify();
            return;
        }
        if matches!(mode, Mode::Room | Mode::Space) && name.trim().is_empty() {
            self.error = Some("Give it a name".into());
            cx.notify();
            return;
        }
        self.working = true;
        self.error = None;
        self.rt.spawn(async move {
            let res = match mode {
                Mode::Room => {
                    account.create(&name, Some(&topic), encrypted, false, parent.as_deref()).await.map(|id| (id, false))
                }
                Mode::Space => account.create_space(&name, Some(&topic), parent.as_deref()).await.map(|id| (id, true)),
                Mode::Join => {
                    // A matrix.to link or matrix: URI brings its own servers to join through.
                    let (target, via) = match accord_core::parse_matrix_link(&address) {
                        Some(link) if link.room().is_some() => {
                            (link.room().unwrap_or_default().to_owned(), link.via().to_vec())
                        }
                        _ => (address.clone(), Vec::new()),
                    };
                    let via: Vec<&str> = via.iter().map(String::as_str).collect();
                    account.join(&target, &via).await.map(|r| (r.room_id().to_owned(), r.is_space()))
                }
                Mode::Dm => {
                    let user = match accord_core::parse_matrix_link(&people) {
                        Some(accord_core::MatrixLink::User(u)) => u,
                        _ => people.clone(),
                    };
                    account.open_dm(&user).await.map(|id| (id, false))
                }
                Mode::Menu | Mode::Explore | Mode::Connect => return,
            };
            let _ = tx.unbounded_send(match res {
                Ok((id, space)) => Msg::Done(RoomKey::new(account_id, id), space),
                Err(e) => Msg::Error(e.to_string()),
            });
        });
        cx.notify();
    }

    /// Look people up in the user directory of the chosen account, 300 ms after the last key.
    fn search(&mut self, cx: &mut Context<Self>) {
        self.search_gen += 1;
        let generation = self.search_gen;
        let term = self.people.read(cx).value().trim().to_owned();
        let Some(account) = self.account.and_then(|id| self.mgr.account(&id).ok()) else { return };
        if term.len() < 2 {
            self.results.clear();
            cx.notify();
            return;
        }
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            if let Ok(results) = account.search_users(&term, 10).await {
                let _ = tx.unbounded_send(Msg::Results(generation, results));
            }
        });
    }

    /// Search the public room directory (the account's own server, or the one typed).
    fn search_directory(&mut self, cx: &mut Context<Self>) {
        self.search_gen += 1;
        let generation = self.search_gen;
        let term = self.directory.read(cx).value().trim().to_owned();
        let server = self.directory_server.read(cx).value().trim().to_owned();
        let Some(account) = self.account.and_then(|id| self.mgr.account(&id).ok()) else { return };
        self.rooms_loading = true;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let server = Some(server.as_str()).filter(|s| !s.is_empty());
            match account.search_public_rooms(server, &term, 30).await {
                Ok(rooms) => {
                    let _ = tx.unbounded_send(Msg::Rooms(generation, rooms));
                }
                Err(e) => {
                    let _ = tx.unbounded_send(Msg::Rooms(generation, Vec::new()));
                    let _ = tx.unbounded_send(Msg::Error(e.to_string()));
                }
            }
        });
        cx.notify();
    }

    /// Look up what the Join address points at.
    fn preview_address(&mut self, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().trim().to_owned();
        let Some(account) = self.account.and_then(|id| self.mgr.account(&id).ok()) else { return };
        if address.is_empty() {
            return;
        }
        let (target, via) = match accord_core::parse_matrix_link(&address) {
            Some(l) if l.room().is_some() => (l.room().unwrap_or_default().to_owned(), l.via().to_vec()),
            _ => (address, Vec::new()),
        };
        self.working = true;
        self.error = None;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let via: Vec<&str> = via.iter().map(String::as_str).collect();
            let _ = tx.unbounded_send(Msg::Preview(account.preview_room(&target, &via).await.ok()));
        });
        cx.notify();
    }

    /// Join a directory room, or ask to join one that is not open.
    fn join_public(&mut self, room: accord_core::PublicRoom, cx: &mut Context<Self>) {
        let Some(account_id) = self.account else { return };
        let Ok(account) = self.mgr.account(&account_id) else { return };
        let server = self.directory_server.read(cx).value().trim().to_owned();
        let tx = self.tx.clone();
        self.working = true;
        self.error = None;
        self.rt.spawn(async move {
            let target = room.alias.clone().unwrap_or_else(|| room.room_id.clone());
            let via: Vec<&str> = Some(server.as_str()).filter(|s| !s.is_empty()).into_iter().collect();
            let msg = if room.open {
                match account.join(&target, &via).await {
                    Ok(r) => Msg::Done(RoomKey::new(account_id, r.room_id().to_owned()), r.is_space()),
                    Err(e) => Msg::Error(e.to_string()),
                }
            } else {
                match account.knock(&target, &via, None).await {
                    Ok(()) => Msg::Knocked,
                    Err(e) => Msg::Error(e.to_string()),
                }
            };
            let _ = tx.unbounded_send(msg);
        });
        cx.notify();
    }

    /// Start a DM with `user` (a result was picked).
    fn message(&mut self, user: String, window: &mut Window, cx: &mut Context<Self>) {
        self.people.update(cx, |s, cx| s.set_value(user, window, cx));
        self.submit(cx);
    }

    fn choice(
        &self,
        id: &'static str,
        icon_name: &str,
        title: &str,
        sub: &str,
        mode: Mode,
        cx: &mut Context<Self>,
    ) -> ListItem {
        ListItem::new(id, SharedString::from(title.to_owned()))
            .supporting(SharedString::from(sub.to_owned()))
            .leading(ListLeading::Icon(sym(icon_name)))
            .trailing(ListTrailing::Icon(sym("chevron_right")))
            .container(SURFACE_HI)
            .expressive(true)
            .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
    }

    /// Which account the new room belongs to (only shown with more than one).
    fn account_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.accounts.len() < 2 {
            return None;
        }
        let n = self.accounts.len();
        let mut list = div().flex().flex_col().gap(px(2.));
        for (i, a) in self.accounts.iter().enumerate() {
            let id = a.meta.id;
            list = list.child(
                ListItem::new(SharedString::from(format!("create-acct-{id}")), a.meta.label.clone())
                    .supporting(a.meta.user_id.clone())
                    .leading(ListLeading::Radio(self.account == Some(id)))
                    .density(ListDensity::Compact)
                    .segment(list_corners(i, n))
                    .container(SURFACE_HI)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.account = Some(id);
                        cx.notify();
                    })),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(typo(div().px(px(4.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child(tr("Account")))
                .child(list)
                .into_any_element(),
        )
    }

    fn toggles(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut rows: Vec<ListItem> = Vec::new();
        if let Some((key, space_name)) = &self.parent {
            if self.account == Some(key.account) {
                rows.push(
                    ListItem::new("create-in-parent", SharedString::from(format!("Add to {space_name}")))
                        .supporting(tr("Members of the space will find it there"))
                        .leading(ListLeading::Icon(sym("workspaces")))
                        .trailing(ListTrailing::Switch(self.in_parent))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.in_parent = !this.in_parent;
                            cx.notify();
                        })),
                );
            }
        }
        if self.mode == Mode::Room {
            rows.push(
                ListItem::new("create-e2ee", tr("End-to-end encryption"))
                    .supporting(tr("Can't be turned off later"))
                    .leading(ListLeading::Icon(sym("lock")))
                    .trailing(ListTrailing::Switch(self.encrypted))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.encrypted = !this.encrypted;
                        cx.notify();
                    })),
            );
        }
        if rows.is_empty() {
            return None;
        }
        let n = rows.len();
        let mut col = div().flex().flex_col().gap(px(2.));
        for (i, r) in rows.into_iter().enumerate() {
            col = col.child(r.density(ListDensity::Compact).segment(list_corners(i, n)).container(SURFACE_HI));
        }
        Some(col.into_any_element())
    }
}

fn field(id: &'static str, label: &str, input: &Entity<InputState>) -> impl IntoElement {
    TextField::new(id, input).outlined().label(SharedString::from(label.to_owned())).w_full()
}

impl CreateView {
    /// Play the close motion (the owner drops the view afterwards).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        cx.notify();
    }
}

fn mode_is_dm(mode: Mode) -> bool {
    mode == Mode::Dm
}

impl Render for CreateView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_col().gap(px(16.)).w_full().px(px(24.));
        let (title, action) = match self.mode {
            Mode::Menu => ("Create or join", None),
            Mode::Room => ("Create a room", Some("Create")),
            Mode::Space => ("Create a space", Some("Create")),
            Mode::Join => ("Join a room or space", Some("Join")),
            Mode::Dm => ("Start a conversation", Some("Message")),
            Mode::Explore => ("Explore public rooms", None),
            Mode::Connect => ("Connect a network", None),
        };
        match self.mode {
            Mode::Menu => {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .rounded(px(24.))
                        .overflow_hidden()
                        .child(self.choice(
                            "c-room",
                            "tag",
                            "Create a room",
                            "A place to talk about one thing",
                            Mode::Room,
                            cx,
                        ))
                        .child(self.choice(
                            "c-space",
                            "workspaces",
                            "Create a space",
                            "Group rooms together, like a server",
                            Mode::Space,
                            cx,
                        ))
                        .child(self.choice(
                            "c-dm",
                            "person_add",
                            "Start a conversation",
                            "Find someone by name or Matrix ID",
                            Mode::Dm,
                            cx,
                        ))
                        .child(self.choice(
                            "c-explore",
                            "explore",
                            "Explore public rooms",
                            "Browse a server's room directory",
                            Mode::Explore,
                            cx,
                        ))
                        .when(self.accounts.iter().any(|a| a.meta.kind == accord_core::AccountKind::Beeper), |d| {
                            d.child(self.choice(
                                "c-connect",
                                "hub",
                                "Connect a network",
                                "WhatsApp, Telegram, Signal and more, through Beeper",
                                Mode::Connect,
                                cx,
                            ))
                        })
                        .child(self.choice(
                            "c-join",
                            "travel_explore",
                            "Join by address",
                            "#room:server or a matrix.to link",
                            Mode::Join,
                            cx,
                        )),
                );
            }
            Mode::Room | Mode::Space => {
                body = body.child(field("create-name", "Name", &self.name)).child(field(
                    "create-topic",
                    "Topic (optional)",
                    &self.topic,
                ));
                if let Some(t) = self.toggles(cx) {
                    body = body.child(t);
                }
                if let Some(p) = self.account_picker(cx) {
                    body = body.child(p);
                }
            }
            Mode::Dm => {
                body = body.child(field("dm-people", "Name or Matrix ID", &self.people));
                let n = self.results.len();
                if n > 0 {
                    let mut list = div().flex().flex_col().gap(px(2.));
                    for (i, u) in self.results.iter().enumerate() {
                        let id = u.user_id.clone();
                        let name = u.display_name.clone().unwrap_or_else(|| u.user_id.clone());
                        list = list.child(
                            ListItem::new(SharedString::from(format!("dm-{}", u.user_id)), name.clone())
                                .supporting(u.user_id.clone())
                                .leading(ListLeading::Monogram(initials(&name)))
                                .density(ListDensity::Compact)
                                .segment(list_corners(i, n))
                                .container(SURFACE_HI)
                                .on_click(cx.listener(move |this, _, window, cx| this.message(id.clone(), window, cx))),
                        );
                    }
                    body = body.child(list);
                }
                if let Some(p) = self.account_picker(cx) {
                    body = body.child(p);
                }
            }
            Mode::Connect => {
                const NETWORKS: [(&str, &str); 10] = [
                    ("whatsapp", "WhatsApp"),
                    ("telegram", "Telegram"),
                    ("signal", "Signal"),
                    ("gmessages", "Google Messages"),
                    ("discord", "Discord"),
                    ("instagram", "Instagram"),
                    ("facebook", "Facebook Messenger"),
                    ("slack", "Slack"),
                    ("linkedin", "LinkedIn"),
                    ("twitter", "X (Twitter)"),
                ];
                body = body.child(
                    typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                        .child(tr("Accord opens a chat with the network's bridge bot and asks it to sign you in. Follow its steps there (scan a QR code or enter a code).")),
                );
                let n = NETWORKS.len();
                let mut list = div().flex().flex_col().gap(px(2.));
                for (i, (proto, name)) in NETWORKS.iter().enumerate() {
                    let proto = proto.to_string();
                    list = list.child(
                        ListItem::new(SharedString::from(format!("net-{proto}")), *name)
                            .leading(ListLeading::Monogram(SharedString::from(
                                name.chars().next().unwrap_or('?').to_string(),
                            )))
                            .trailing(ListTrailing::Icon(sym("chevron_right")))
                            .density(ListDensity::Compact)
                            .segment(list_corners(i, n))
                            .container(SURFACE_HI)
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(CreateEvent::Connect(proto.clone())))),
                    );
                }
                body = body.child(list);
            }
            Mode::Explore => {
                body = body.child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(div().flex_1().child(field("dir-term", "Search", &self.directory)))
                        .child(div().w(px(160.)).child(field(
                            "dir-server",
                            "Server (optional)",
                            &self.directory_server,
                        ))),
                );
                if self.rooms_loading && self.rooms.is_empty() {
                    body = body.child(
                        div()
                            .flex()
                            .justify_center()
                            .py(px(16.))
                            .child(LoadingIndicator::new("dir-loading", "Loading")),
                    );
                }
                let n = self.rooms.len();
                let mut list = div().id("dir-list").max_h(px(360.)).overflow_y_scroll().flex().flex_col().gap(px(2.));
                for (i, r) in self.rooms.iter().enumerate() {
                    let name = r.name.clone().or_else(|| r.alias.clone()).unwrap_or_else(|| r.room_id.clone());
                    let mut sub = format!("{} members", r.members);
                    if r.is_space {
                        sub = format!("Space · {sub}");
                    }
                    if let Some(t) = &r.topic {
                        sub = format!("{sub} · {}", t.lines().next().unwrap_or_default());
                    }
                    let room = r.clone();
                    list = list.child(
                        ListItem::new(SharedString::from(format!("dir-{}", r.room_id)), name.clone())
                            .supporting(sub)
                            .leading(ListLeading::Monogram(initials(&name)))
                            .trailing_text(if r.open { "Join" } else { "Request to join" })
                            .density(ListDensity::Compact)
                            .segment(list_corners(i, n))
                            .container(SURFACE_HI)
                            .on_click(cx.listener(move |this, _, _, cx| this.join_public(room.clone(), cx))),
                    );
                }
                if n > 0 {
                    body = body.child(list);
                } else if !self.rooms_loading {
                    body = body
                        .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(tr("No rooms found.")));
                }
                if let Some(p) = self.account_picker(cx) {
                    body = body.child(p);
                }
            }
            Mode::Join => {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().child(field("join-address", "Address or link", &self.address)))
                        .child(
                            MaterialButton::new("join-preview")
                                .variant(ButtonVariant::Tonal)
                                .child(tr("Preview"))
                                .on_click(cx.listener(|this, _, _, cx| this.preview_address(cx))),
                        ),
                );
                if let Some(p) = &self.preview {
                    let name = p.name.clone().or(p.alias.clone()).unwrap_or_else(|| p.room_id.clone());
                    body = body.child(
                        div()
                            .p(px(16.))
                            .rounded(px(20.))
                            .bg(c(SURFACE_HI))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(typo(div(), TypeRole::TitleMedium).child(name))
                            .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall).child(format!(
                                "{}{} members · {}",
                                if p.is_space { "Space · " } else { "" },
                                p.members,
                                if p.open { "anyone can join" } else { "invite or request needed" }
                            )))
                            .when_some(p.topic.clone(), |d, t| d.child(typo(div(), TypeRole::BodyMedium).child(t))),
                    );
                }
                if let Some(p) = self.account_picker(cx) {
                    body = body.child(p);
                }
            }
        }
        if self.working {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(LoadingIndicator::new("create-loading", "Working"))
                    .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyLarge).child(tr("Talking to the server…"))),
            );
        }
        if let Some(n) = &self.notice {
            body = body.child(
                typo(
                    div().p(px(12.)).rounded(px(16.)).bg(c(PRIMARY_CONT)).text_color(c(ON_PRIMARY_CONT)),
                    TypeRole::BodyMedium,
                )
                .child(n.clone()),
            );
        }
        if let Some(e) = &self.error {
            body = body.child(
                typo(
                    div().p(px(12.)).rounded(px(16.)).bg(c(DANGER_CONT)).text_color(c(ON_DANGER_CONT)),
                    TypeRole::BodyMedium,
                )
                .child(e.clone()),
            );
        }

        let mut dialog =
            MaterialDialog::new("create-dialog").width(520.).headline(title).content(body).modal(self.open).on_dismiss(
                {
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |_, cx| cx.emit(CreateEvent::Close));
                    }
                },
            );
        dialog = if self.mode == Mode::Menu {
            dialog.action(
                MaterialButton::new("create-cancel")
                    .variant(ButtonVariant::Text)
                    .child(tr("Cancel"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CreateEvent::Close))),
            )
        } else {
            dialog.action(
                MaterialButton::new("create-back")
                    .variant(ButtonVariant::Text)
                    .child(tr("Back"))
                    .on_click(cx.listener(|this, _, _, cx| this.set_mode(Mode::Menu, cx))),
            )
        };
        if let Some(label) = action {
            dialog = dialog.action(
                MaterialButton::new("create-go")
                    .variant(ButtonVariant::Filled)
                    .disabled(self.working)
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
            );
        }
        dialog
    }
}
