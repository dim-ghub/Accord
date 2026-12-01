//! Add-account / sign-in-again dialog: server choice, then Beeper email code, OAuth in the
//! browser, or password.

use std::sync::Arc;

use accord_core::{AccountId, AccountManager, PendingLogin};
use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, SharedString, Window};
use gpui_kit::component::input::InputState;
use gpui_kit_material::{prelude::*, tokens::typography::TypeRole};
use tokio::{runtime::Handle, sync::Mutex};

use crate::theme::*;

pub enum LoginEvent {
    Close,
    SignedIn(AccountId),
    /// Open the camera to scan the other device's sign-in QR code (Android).
    ScanQr,
}

#[derive(Clone, PartialEq)]
enum Step {
    Server,
    Working(String),
    BeeperEmail,
    BeeperCode,
    Password,
    Browser(String),
    /// QR sign-in: the code to show, then the check code to type, then approval elsewhere.
    QrShow(Vec<u8>),
    QrCheck,
    QrConfirm(String),
    /// We scanned the other device's code: type this two-digit code there.
    QrShowCode(u8),
}

enum Msg {
    Step(Step),
    Sso(bool),
    Error(String),
    Done(AccountId),
}

pub struct LoginView {
    mgr: Arc<AccountManager>,
    rt: Handle,
    step: Step,
    error: Option<String>,
    reauth: Option<AccountId>,
    pending: Arc<Mutex<Option<PendingLogin>>>,
    server: Entity<InputState>,
    email: Entity<InputState>,
    code: Entity<InputState>,
    user: Entity<InputState>,
    pass: Entity<InputState>,
    tx: mpsc::UnboundedSender<Msg>,
    /// The next browser sign-in opens on "create account".
    register: bool,
    /// The server also offers single sign-on (shown beside the password form).
    sso_available: bool,
    /// The next sign-in uses a QR code.
    qr: bool,
    /// Where the typed check code goes during QR sign-in.
    qr_check_tx: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<u8>>>>,
    /// The running sign-in task (aborted when switching to scanning a code).
    flow: Option<tokio::task::AbortHandle>,
    check: Entity<InputState>,
    /// False while the dialog plays its close motion.
    open: bool,
}

impl EventEmitter<LoginEvent> for LoginView {}

impl LoginView {
    pub fn new(
        mgr: Arc<AccountManager>,
        rt: Handle,
        reauth: Option<AccountId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                if this
                    .update(cx, |this, cx| {
                        match msg {
                            Msg::Step(s) => {
                                this.error = None;
                                this.step = s;
                            }
                            Msg::Error(e) => {
                                this.error = Some(e);
                                if matches!(this.step, Step::Working(_) | Step::Browser(_)) {
                                    this.step = Step::Server;
                                }
                            }
                            Msg::Done(id) => cx.emit(LoginEvent::SignedIn(id)),
                            Msg::Sso(on) => this.sso_available = on,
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
            step: Step::Server,
            error: None,
            reauth,
            pending: Arc::new(Mutex::new(None)),
            server: cx.new(|cx| InputState::new(window, cx)),
            email: cx.new(|cx| InputState::new(window, cx)),
            code: cx.new(|cx| InputState::new(window, cx)),
            user: cx.new(|cx| InputState::new(window, cx)),
            pass: cx.new(|cx| InputState::new(window, cx).masked(true)),
            tx,
            register: false,
            sso_available: false,
            qr: false,
            qr_check_tx: Default::default(),
            flow: None,
            check: cx.new(|cx| InputState::new(window, cx)),
            open: true,
        };
        if let Some(id) = reauth {
            this.begin(None, Some(id));
        }
        this
    }

    /// Discover the server (or start re-auth) and move to the right step.
    fn begin(&mut self, server: Option<String>, reauth: Option<AccountId>) {
        self.step = Step::Working("Contacting the server…".into());
        let register = std::mem::take(&mut self.register);
        let qr = std::mem::take(&mut self.qr);
        let qr_check_tx = self.qr_check_tx.clone();
        let (mgr, pending, tx) = (self.mgr.clone(), self.pending.clone(), self.tx.clone());
        let task = self.rt.spawn(async move {
            let res = match (reauth, server) {
                (Some(id), _) => mgr.begin_reauth(&id).await,
                (None, Some(s)) => mgr.begin_login(&s).await,
                _ => return,
            };
            match res {
                Ok(p) => {
                    let m = p.methods.clone();
                    *pending.lock().await = Some(p);
                    let _ = tx.unbounded_send(Msg::Sso(m.sso));
                    let step = if m.beeper_email_code {
                        Step::BeeperEmail
                    } else if m.oauth && qr {
                        Self::run_qr(mgr, pending, tx, qr_check_tx).await;
                        return;
                    } else if m.oauth {
                        // Start the browser flow immediately.
                        let _ = tx.unbounded_send(Msg::Step(Step::Browser("Opening your browser…".into())));
                        Self::run_oauth(mgr, pending, tx, register).await;
                        return;
                    } else if m.password {
                        Step::Password
                    } else if m.sso {
                        // Single sign-on only: straight to the browser.
                        let _ = tx.unbounded_send(Msg::Step(Step::Browser("Opening your browser…".into())));
                        Self::run_sso(mgr, pending, tx).await;
                        return;
                    } else {
                        let _ = tx
                            .unbounded_send(Msg::Error("This server has no sign-in method Accord supports yet".into()));
                        return;
                    };
                    let _ = tx.unbounded_send(Msg::Step(step));
                }
                Err(e) => {
                    let _ = tx.unbounded_send(Msg::Error(e.to_string()));
                }
            }
        });
        self.flow = Some(task.abort_handle());
    }

    /// The camera read the other device's sign-in code: stop showing ours and sign in with it.
    pub fn scanned_qr(&mut self, code: Vec<u8>, cx: &mut Context<Self>) {
        if let Some(flow) = self.flow.take() {
            flow.abort();
        }
        self.error = None;
        self.step = Step::Working("Connecting to your other device…".into());
        let (mgr, pending, tx) = (self.mgr.clone(), self.pending.clone(), self.tx.clone());
        let task = self.rt.spawn(Self::run_qr_scanned(mgr, pending, tx, code));
        self.flow = Some(task.abort_handle());
        cx.notify();
    }

    /// Sign in with a code scanned from a signed-in device.
    async fn run_qr_scanned(
        mgr: Arc<AccountManager>,
        pending: Arc<Mutex<Option<PendingLogin>>>,
        tx: mpsc::UnboundedSender<Msg>,
        code: Vec<u8>,
    ) {
        let (steps_tx, mut steps_rx) = tokio::sync::mpsc::unbounded_channel();
        let forward = {
            let tx = tx.clone();
            tokio::spawn(async move {
                while let Some(step) = steps_rx.recv().await {
                    let s = match step {
                        accord_core::QrLoginStep::ShowCheckCode(c) => Step::QrShowCode(c),
                        accord_core::QrLoginStep::ConfirmOnOtherDevice(code) => Step::QrConfirm(code),
                        accord_core::QrLoginStep::Finishing => {
                            Step::Working("Bringing over your encryption keys…".into())
                        }
                        accord_core::QrLoginStep::ShowQr(_) | accord_core::QrLoginStep::EnterCheckCode => continue,
                    };
                    let _ = tx.unbounded_send(Msg::Step(s));
                }
            })
        };
        let run = async {
            {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.qr_login_scanned(&code, steps_tx).await?;
            }
            Self::finish(mgr, pending).await
        };
        let res = run.await;
        forward.abort();
        let _ = tx.unbounded_send(match res {
            Ok(id) => Msg::Done(id),
            Err(e) => Msg::Error(e.to_string()),
        });
    }

    async fn run_oauth(
        mgr: Arc<AccountManager>,
        pending: Arc<Mutex<Option<PendingLogin>>>,
        tx: mpsc::UnboundedSender<Msg>,
        register: bool,
    ) {
        let run = async {
            let (redirect, waiter) = accord_core::loopback_redirect().await?;
            let url = {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.oauth_start_with(redirect, register).await?
            };
            crate::os::open_url(url.as_str());
            let _ = tx.unbounded_send(Msg::Step(Step::Browser(url.to_string())));
            let query = waiter
                .await
                .ok_or_else(|| accord_core::Error::Other("the browser sign-in was not completed".into()))?;
            {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.oauth_finish(&query.0).await?;
            }
            Self::finish(mgr, pending).await
        };
        match run.await {
            Ok(id) => {
                let _ = tx.unbounded_send(Msg::Done(id));
            }
            Err(e) => {
                let _ = tx.unbounded_send(Msg::Error(e.to_string()));
            }
        }
    }

    /// Sign in by showing a QR code to an already signed-in device.
    async fn run_qr(
        mgr: Arc<AccountManager>,
        pending: Arc<Mutex<Option<PendingLogin>>>,
        tx: mpsc::UnboundedSender<Msg>,
        check_tx: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<u8>>>>,
    ) {
        let (steps_tx, mut steps_rx) = tokio::sync::mpsc::unbounded_channel();
        let (code_tx, code_rx) = tokio::sync::mpsc::unbounded_channel();
        *check_tx.lock().unwrap() = Some(code_tx);
        let forward = {
            let tx = tx.clone();
            tokio::spawn(async move {
                while let Some(step) = steps_rx.recv().await {
                    let s = match step {
                        accord_core::QrLoginStep::ShowQr(bytes) => Step::QrShow(bytes),
                        accord_core::QrLoginStep::EnterCheckCode => Step::QrCheck,
                        accord_core::QrLoginStep::ConfirmOnOtherDevice(code) => Step::QrConfirm(code),
                        accord_core::QrLoginStep::Finishing => {
                            Step::Working("Bringing over your encryption keys…".into())
                        }
                        accord_core::QrLoginStep::ShowCheckCode(c) => Step::QrShowCode(c),
                    };
                    let _ = tx.unbounded_send(Msg::Step(s));
                }
            })
        };
        let run = async {
            {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.qr_login(steps_tx, code_rx).await?;
            }
            Self::finish(mgr, pending).await
        };
        let res = run.await;
        forward.abort();
        let _ = tx.unbounded_send(match res {
            Ok(id) => Msg::Done(id),
            Err(e) => Msg::Error(e.to_string()),
        });
    }

    /// Legacy single sign-on (`m.login.sso`): the server's page in the browser, then back here.
    async fn run_sso(
        mgr: Arc<AccountManager>,
        pending: Arc<Mutex<Option<PendingLogin>>>,
        tx: mpsc::UnboundedSender<Msg>,
    ) {
        let run = async {
            let (redirect, waiter) = accord_core::loopback_redirect().await?;
            let url = {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.sso_start(&redirect, None).await?
            };
            crate::os::open_url(&url);
            let _ = tx.unbounded_send(Msg::Step(Step::Browser(url.clone())));
            let query = waiter
                .await
                .ok_or_else(|| accord_core::Error::Other("the browser sign-in was not completed".into()))?;
            {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.sso_finish(&query.0).await?;
            }
            Self::finish(mgr, pending).await
        };
        match run.await {
            Ok(id) => {
                let _ = tx.unbounded_send(Msg::Done(id));
            }
            Err(e) => {
                let _ = tx.unbounded_send(Msg::Error(e.to_string()));
            }
        }
    }

    async fn finish(
        mgr: Arc<AccountManager>,
        pending: Arc<Mutex<Option<PendingLogin>>>,
    ) -> accord_core::Result<AccountId> {
        let p = pending.lock().await.take().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
        mgr.finish_login(p).await
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let (mgr, pending, tx) = (self.mgr.clone(), self.pending.clone(), self.tx.clone());
        match self.step.clone() {
            Step::Server => {
                let s = self.server.read(cx).value().to_string();
                if !s.trim().is_empty() {
                    self.begin(Some(s.trim().to_owned()), None);
                }
            }
            Step::BeeperEmail => {
                let email = self.email.read(cx).value().to_string();
                self.step = Step::Working("Sending the code…".into());
                self.rt.spawn(async move {
                    let r = match pending.lock().await.as_ref() {
                        Some(p) => p.beeper_request_code(email.trim()).await,
                        None => Err(accord_core::Error::Other("login expired".into())),
                    };
                    let _ = tx.unbounded_send(match r {
                        Ok(()) => Msg::Step(Step::BeeperCode),
                        Err(e) => Msg::Error(e.to_string()),
                    });
                });
            }
            Step::BeeperCode => {
                let code = self.code.read(cx).value().to_string();
                self.step = Step::Working("Signing in…".into());
                self.rt.spawn(async move {
                    let r = async {
                        {
                            let guard = pending.lock().await;
                            let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                            p.beeper_submit_code(&code).await?;
                        }
                        Self::finish(mgr, pending).await
                    }
                    .await;
                    let _ = tx.unbounded_send(match r {
                        Ok(id) => Msg::Done(id),
                        Err(e) => Msg::Error(e.to_string()),
                    });
                });
            }
            Step::Password => {
                let user = self.user.read(cx).value().to_string();
                let pass = self.pass.read(cx).value().to_string();
                self.step = Step::Working("Signing in…".into());
                self.rt.spawn(async move {
                    let r = async {
                        {
                            let guard = pending.lock().await;
                            let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                            p.login_password(user.trim(), &pass).await?;
                        }
                        Self::finish(mgr, pending).await
                    }
                    .await;
                    let _ = tx.unbounded_send(match r {
                        Ok(id) => Msg::Done(id),
                        Err(e) => Msg::Error(e.to_string()),
                    });
                });
            }
            _ => {}
        }
        cx.notify();
    }

    fn choice(
        &self,
        id: &'static str,
        letter: &str,
        title: &str,
        sub: &str,
        server: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        ListItem::new(id, SharedString::from(title.to_owned()))
            .supporting(SharedString::from(sub.to_owned()))
            .leading(ListLeading::Monogram(SharedString::from(letter.to_owned())))
            .trailing(ListTrailing::Icon(sym("chevron_right")))
            .container(ColorRole::SURFACE_CONTAINER_HIGH)
            .expressive(true)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.begin(Some(server.into()), None);
                cx.notify();
            }))
    }
}

fn field(id: &'static str, label: &str, input: &Entity<InputState>) -> impl IntoElement {
    div().px(px(24.)).child(TextField::new(id, input).outlined().label(SharedString::from(label.to_owned())).w_full())
}

/// A QR code drawn from its modules (dark squares on a white card, with the quiet zone).
pub(crate) fn qr_image(bytes: &[u8]) -> AnyElement {
    let Ok(code) = qrcode::QrCode::new(bytes) else {
        return div().child(tr("Couldn't make the QR code")).into_any_element();
    };
    let width = code.width();
    let colors = code.to_colors();
    let cell = (240.0 / width as f32).floor().max(2.);
    let mut grid = div().flex().flex_col();
    for y in 0..width {
        let mut row = div().flex();
        for x in 0..width {
            let dark = colors[y * width + x] == qrcode::Color::Dark;
            row = row.child(div().size(px(cell)).when(dark, |d| d.bg(gpui::black())));
        }
        grid = grid.child(row);
    }
    div().p(px(cell * 4.)).rounded(px(16.)).bg(gpui::white()).child(grid).into_any_element()
}

fn primary_button(id: &'static str, label: &str) -> MaterialButton {
    MaterialButton::new(id).variant(ButtonVariant::Filled).child(SharedString::from(label.to_owned()))
}

impl LoginView {
    /// Play the close motion (the owner drops the view afterwards).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        cx.notify();
    }
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.reauth.is_some() { "Sign in again" } else { "Add an account" };
        let mut body = div().flex().flex_col().gap(px(16.)).w_full();
        let mut actions: Vec<AnyElement> = Vec::new();
        match &self.step {
            Step::Server => {
                body = body
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .rounded(px(24.))
                            .overflow_hidden()
                            .child(self.choice(
                                "beeper",
                                "B",
                                "Beeper",
                                "WhatsApp, Telegram, Messages and more",
                                "beeper.com",
                                cx,
                            ))
                            .child(self.choice(
                                "mxorg",
                                "M",
                                "matrix.org",
                                "Sign in with your browser",
                                "matrix.org",
                                cx,
                            ))
                            .child(
                                ListItem::new("mxorg-qr", tr("Sign in with a QR code"))
                                    .supporting(tr("Scan it with a phone that's already signed in"))
                                    .leading(ListLeading::Icon(sym("qr_code_2")))
                                    .trailing(ListTrailing::Icon(sym("chevron_right")))
                                    .container(ColorRole::SURFACE_CONTAINER_HIGH)
                                    .expressive(true)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.qr = true;
                                        this.begin(Some("matrix.org".into()), None);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ListItem::new("mxorg-new", tr("Create a matrix.org account"))
                                    .supporting(tr("Sign up in your browser"))
                                    .leading(ListLeading::Icon(sym("person_add")))
                                    .trailing(ListTrailing::Icon(sym("chevron_right")))
                                    .container(ColorRole::SURFACE_CONTAINER_HIGH)
                                    .expressive(true)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.register = true;
                                        this.begin(Some("matrix.org".into()), None);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(field("server", "Other homeserver", &self.server));
                actions.push(
                    primary_button("next", "Continue")
                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                        .into_any_element(),
                );
            }
            Step::Working(msg) => {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .py(px(24.))
                        .child(LoadingIndicator::new("login-loading", "Working"))
                        .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyLarge).child(msg.clone())),
                );
            }
            Step::BeeperEmail => {
                body = body.child(field("email", "Beeper email", &self.email));
                actions.push(
                    primary_button("send-code", "Send code")
                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                        .into_any_element(),
                );
            }
            Step::BeeperCode => {
                body = body
                    .child(
                        typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                            .child(tr("Beeper emailed you a sign-in code.")),
                    )
                    .child(field("code", "Code", &self.code));
                actions.push(
                    primary_button("sign-in", "Sign in")
                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                        .into_any_element(),
                );
            }
            Step::Password => {
                body = body.child(field("user", "Username", &self.user)).child(field("pass", "Password", &self.pass));
                if self.sso_available {
                    actions.push(
                        MaterialButton::new("use-sso")
                            .variant(ButtonVariant::Text)
                            .child(tr("Single sign-on"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let (mgr, pending, tx) = (this.mgr.clone(), this.pending.clone(), this.tx.clone());
                                this.step = Step::Browser("Opening your browser…".into());
                                this.rt.spawn(Self::run_sso(mgr, pending, tx));
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                actions.push(
                    primary_button("sign-in", "Sign in")
                        .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                        .into_any_element(),
                );
            }
            Step::QrShow(bytes) => {
                body = body
                    .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(
                        "On a device that's already signed in (Element X: Settings › Link new device), scan this code.",
                    ))
                    .child(div().flex().justify_center().child(qr_image(bytes)));
                // Or the other way round: scan the code a signed-in device shows.
                if accord_core::CAN_SCAN_QR {
                    actions.push(
                        MaterialButton::new("qr-scan-instead")
                            .variant(ButtonVariant::Text)
                            .icon(sym("qr_code_scanner"))
                            .child(tr("Scan their code instead"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(LoginEvent::ScanQr)))
                            .into_any_element(),
                    );
                }
            }
            Step::QrShowCode(code) => {
                body = body
                    .child(
                        typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                            .child(tr("Type this code on your other device:")),
                    )
                    .child(div().flex().justify_center().child(typo(div(), TypeRole::DisplayMedium).child(format!("{code:02}"))));
            }
            Step::QrCheck => {
                body = body
                    .child(
                        typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                            .child(tr("Type the two-digit code your other device shows.")),
                    )
                    .child(field("qr-check", "Code", &self.check));
                actions.push(
                    primary_button("qr-check-go", "Continue")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let code = this.check.read(cx).value().trim().parse::<u8>().ok();
                            match (code, this.qr_check_tx.lock().unwrap().as_ref()) {
                                (Some(code), Some(tx)) => {
                                    let _ = tx.send(code);
                                    this.step = Step::Working("Checking…".into());
                                }
                                _ => this.error = Some("Type the two digits shown on your other device".into()),
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            Step::QrConfirm(code) => {
                body =
                    body.child(typo(div(), TypeRole::BodyLarge).child(format!(
                        "Approve the sign-in on your other device. If it asks for a code, it's {code}."
                    )));
            }
            Step::Browser(url) => {
                body = body
                    .child(
                        typo(div(), TypeRole::BodyLarge)
                            .child(tr("Finish signing in in your browser, then come back here.")),
                    )
                    .child(typo(div().text_color(c(ON_MUTED)), TypeRole::BodySmall).child(url.clone()));
            }
        }
        if let Some(e) = &self.error {
            body = body.child(
                typo(
                    div().mx(px(24.)).p(px(12.)).rounded(px(16.)).bg(c(DANGER_CONT)).text_color(c(ON_DANGER_CONT)),
                    TypeRole::BodyMedium,
                )
                .child(e.clone()),
            );
        }
        let mut dialog = MaterialDialog::new("login-dialog")
            .width(520.)
            .headline(title)
            .content(body)
            .modal(self.open)
            .on_dismiss({
                let this = cx.entity().downgrade();
                move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.emit(LoginEvent::Close));
                }
            })
            .action(
                MaterialButton::new("login-cancel")
                    .variant(ButtonVariant::Text)
                    .child(tr("Cancel"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(LoginEvent::Close))),
            );
        for a in actions {
            dialog = dialog.action(a);
        }
        dialog
    }
}
