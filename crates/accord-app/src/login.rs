//! Add-account / sign-in-again dialog: server choice, then Beeper email code, OAuth in the
//! browser, or password.

use std::sync::Arc;

use accord_core::{AccountId, AccountManager, PendingLogin};
use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{div, prelude::*, px, Context, Entity, EventEmitter, FontWeight, SharedString, Window};
use gpui_component::input::{Input, InputState};
use tokio::{runtime::Handle, sync::Mutex};

use crate::theme::*;

pub enum LoginEvent {
    Close,
    SignedIn(AccountId),
}

#[derive(Clone, PartialEq)]
enum Step {
    Server,
    Working(String),
    BeeperEmail,
    BeeperCode,
    Password,
    Browser(String),
}

enum Msg {
    Step(Step),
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
            server: cx.new(|cx| InputState::new(window, cx).placeholder("Homeserver, e.g. example.org")),
            email: cx.new(|cx| InputState::new(window, cx).placeholder("you@example.com")),
            code: cx.new(|cx| InputState::new(window, cx).placeholder("6-digit code")),
            user: cx.new(|cx| InputState::new(window, cx).placeholder("Username")),
            pass: cx.new(|cx| InputState::new(window, cx).placeholder("Password").masked(true)),
            tx,
        };
        if let Some(id) = reauth {
            this.begin(None, Some(id));
        }
        this
    }

    /// Discover the server (or start re-auth) and move to the right step.
    fn begin(&mut self, server: Option<String>, reauth: Option<AccountId>) {
        self.step = Step::Working("Contacting the server…".into());
        let (mgr, pending, tx) = (self.mgr.clone(), self.pending.clone(), self.tx.clone());
        self.rt.spawn(async move {
            let res = match (reauth, server) {
                (Some(id), _) => mgr.begin_reauth(&id).await,
                (None, Some(s)) => mgr.begin_login(&s).await,
                _ => return,
            };
            match res {
                Ok(p) => {
                    let m = p.methods.clone();
                    *pending.lock().await = Some(p);
                    let step = if m.beeper_email_code {
                        Step::BeeperEmail
                    } else if m.oauth {
                        // Start the browser flow immediately.
                        let _ = tx.unbounded_send(Msg::Step(Step::Browser("Opening your browser…".into())));
                        Self::run_oauth(mgr, pending, tx).await;
                        return;
                    } else if m.password {
                        Step::Password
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
    }

    async fn run_oauth(
        mgr: Arc<AccountManager>,
        pending: Arc<Mutex<Option<PendingLogin>>>,
        tx: mpsc::UnboundedSender<Msg>,
    ) {
        let run = async {
            let (redirect, waiter) = accord_core::loopback_redirect().await?;
            let url = {
                let guard = pending.lock().await;
                let p = guard.as_ref().ok_or_else(|| accord_core::Error::Other("login expired".into()))?;
                p.oauth_start(redirect).await?
            };
            let _ = open::that_detached(url.as_str());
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

    #[allow(clippy::too_many_arguments)]
    fn choice(
        &self,
        id: &'static str,
        letter: &str,
        bg: u32,
        fg: u32,
        title: &str,
        sub: &str,
        server: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(16.))
            .p(px(16.))
            .rounded(px(24.))
            .bg(c(SURFACE_HI))
            .cursor_pointer()
            .hover(|s| s.bg(c(PRIMARY_CONT)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.begin(Some(server.into()), None);
                cx.notify();
            }))
            .child(
                div()
                    .size(px(48.))
                    .rounded(px(16.))
                    .bg(c(bg))
                    .text_color(c(fg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(18.))
                    .child(SharedString::from(letter.to_owned())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_size(px(16.))
                            .child(SharedString::from(title.to_owned())),
                    )
                    .child(div().text_size(px(13.)).text_color(c(ON_VAR)).child(SharedString::from(sub.to_owned()))),
            )
    }
}

fn field(label: &str, input: &Entity<InputState>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::BOLD)
                .text_color(c(ON_VAR))
                .child(SharedString::from(label.to_owned())),
        )
        .child(Input::new(input))
}

fn primary_button(id: &'static str, label: &str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(52.))
        .px(px(28.))
        .rounded(px(18.))
        .bg(c(PRIMARY))
        .text_color(c(ON_PRIMARY))
        .font_weight(FontWeight::EXTRA_BOLD)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .child(SharedString::from(label.to_owned()))
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.reauth.is_some() { "Sign in again" } else { "Add an account" };
        let mut body = div().flex().flex_col().gap(px(14.));
        match &self.step {
            Step::Server => {
                body = body
                    .child(self.choice(
                        "beeper",
                        "B",
                        0x2A2350,
                        0xCFC6FF,
                        "Beeper",
                        "WhatsApp, Telegram, Messages and more",
                        "beeper.com",
                        cx,
                    ))
                    .child(self.choice(
                        "mxorg",
                        "M",
                        0x123A30,
                        0x9FF0D3,
                        "matrix.org",
                        "Sign in with your browser",
                        "matrix.org",
                        cx,
                    ))
                    .child(field("Other homeserver", &self.server))
                    .child(
                        primary_button("next", "Continue").on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                    );
            }
            Step::Working(msg) => {
                body = body.child(div().py(px(40.)).text_color(c(ON_VAR)).child(msg.clone()));
            }
            Step::BeeperEmail => {
                body = body.child(field("Beeper email", &self.email)).child(
                    primary_button("send-code", "Send code").on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                );
            }
            Step::BeeperCode => {
                body = body
                    .child(div().text_size(px(14.)).text_color(c(ON_VAR)).child("Beeper emailed you a sign-in code."))
                    .child(field("Code", &self.code))
                    .child(
                        primary_button("sign-in", "Sign in").on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                    );
            }
            Step::Password => {
                body = body.child(field("Username", &self.user)).child(field("Password", &self.pass)).child(
                    primary_button("sign-in", "Sign in").on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                );
            }
            Step::Browser(url) => {
                body = body
                    .child(div().text_size(px(15.)).child("Finish signing in in your browser, then come back here."))
                    .child(div().text_size(px(12.)).text_color(c(ON_MUTED)).child(url.clone()));
            }
        }
        if let Some(e) = &self.error {
            body = body.child(
                div()
                    .p(px(12.))
                    .rounded(px(16.))
                    .bg(c(0x3A1A17))
                    .text_color(c(0xFFB4A9))
                    .text_size(px(14.))
                    .child(e.clone()),
            );
        }

        div()
            .w(px(520.))
            .p(px(32.))
            .rounded(px(36.))
            .bg(c(SURFACE))
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().text_size(px(28.)).font_weight(FontWeight::EXTRA_BOLD).child(title))
                    .child(
                        div()
                            .id("close-login")
                            .size(px(40.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(c(SURFACE_HIER)))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(LoginEvent::Close)))
                            .child(icon("x", 20., ON_VAR)),
                    ),
            )
            .child(body)
    }
}
