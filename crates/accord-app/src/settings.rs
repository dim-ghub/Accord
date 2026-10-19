//! The Settings page: accounts, profile, encryption and sessions, notifications, appearance,
//! chat behaviour, keyboard shortcuts and about.

use std::sync::Arc;

use accord_core::{AccountId, AccountManager, AccountState, AccountSummary, DeviceInfo, EncryptionStatus};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, SharedString, Window};
use gpui_kit::component::input::InputState;
use gpui_kit_material::{
    prelude::*,
    tokens::{shape::list_corners, typography::TypeRole},
};
use tokio::runtime::Handle;

use crate::{
    bridge::on_backend,
    prefs::{Layout, Prefs, ThemeChoice, ACCENTS},
    theme::*,
};

pub enum SettingsEvent {
    Close,
    AddAccount,
    Verify(AccountId),
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Accounts,
    Profile,
    Security,
    Notifications,
    Appearance,
    Chat,
    Shortcuts,
    About,
}

const SECTIONS: [(Section, &str, &str); 8] = [
    (Section::Accounts, "group", "Accounts"),
    (Section::Profile, "person", "Profile"),
    (Section::Security, "shield_lock", "Encryption & sessions"),
    (Section::Notifications, "notifications", "Notifications"),
    (Section::Appearance, "palette", "Appearance"),
    (Section::Chat, "chat", "Chat"),
    (Section::Shortcuts, "keyboard", "Keyboard shortcuts"),
    (Section::About, "info", "About"),
];

/// Account colours offered for the rail dots and tags.
const ACCOUNT_COLORS: [u32; 8] = [0x9C8CFF, 0x5BC0EB, 0x43A047, 0xF9A825, 0xF4511E, 0xE91E63, 0x26A69A, 0x8D6E63];

/// What Settings loaded for the selected account.
#[derive(Default)]
struct AccountData {
    status: Option<EncryptionStatus>,
    devices: Vec<DeviceInfo>,
    keywords: Vec<String>,
    dm_mode: Option<accord_core::RoomNotificationMode>,
    group_mode: Option<accord_core::RoomNotificationMode>,
    manage_url: Option<String>,
    ignored: Vec<String>,
}

pub struct SettingsView {
    mgr: Arc<AccountManager>,
    rt: Handle,
    section: Section,
    accounts: Vec<AccountSummary>,
    account: Option<AccountId>,
    data: AccountData,
    notice: Option<String>,
    /// A recovery key to show once (set up / reset).
    show_key: Option<String>,
    label: Entity<InputState>,
    display_name: Entity<InputState>,
    recovery: Entity<InputState>,
    passphrase: Entity<InputState>,
    keyword: Entity<InputState>,
    password: Entity<InputState>,
    new_password: Entity<InputState>,
    new_password2: Entity<InputState>,
    /// Deactivation also asks the server to forget your messages.
    erase: bool,
    rename: Entity<InputState>,
    renaming: Option<String>,
    confirm: Option<(String, Confirmed)>,
}

type Confirmed = Box<dyn Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>)>;

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(
        mgr: Arc<AccountManager>,
        rt: Handle,
        account: Option<AccountId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let accounts = mgr.summaries();
        let account = account.or_else(|| accounts.first().map(|a| a.meta.id));
        let input = |cx: &mut Context<Self>, window: &mut Window| cx.new(|cx| InputState::new(window, cx));
        let mut this = Self {
            rt,
            section: Section::Accounts,
            accounts,
            account,
            data: AccountData::default(),
            notice: None,
            show_key: None,
            label: input(cx, window),
            display_name: input(cx, window),
            recovery: input(cx, window),
            passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
            keyword: input(cx, window),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            new_password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            new_password2: cx.new(|cx| InputState::new(window, cx).masked(true)),
            erase: false,
            rename: input(cx, window),
            renaming: None,
            confirm: None,
            mgr,
        };
        this.load(window, cx);
        this
    }

    fn summary(&self) -> Option<&AccountSummary> {
        self.accounts.iter().find(|a| Some(a.meta.id) == self.account)
    }

    /// Load the selected account's details.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.accounts = self.mgr.summaries();
        let Some(id) = self.account else { return };
        if let Some(a) = self.summary() {
            let (label, name) = (a.meta.label.clone(), a.display_name.clone().unwrap_or_default());
            self.label.update(cx, |s, cx| s.set_value(label, window, cx));
            self.display_name.update(cx, |s, cx| s.set_value(name, window, cx));
        }
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move {
            let a = mgr.account(&id)?;
            Ok::<_, accord_core::Error>(AccountData {
                status: a.encryption_status().await.ok(),
                devices: a.devices().await.unwrap_or_default(),
                keywords: a.keywords().await,
                dm_mode: Some(a.default_notification_mode(true).await),
                group_mode: Some(a.default_notification_mode(false).await),
                manage_url: a.account_management_url().await,
                ignored: a.ignored_users(),
            })
        });
        cx.spawn(async move |this, cx| {
            if let Some(Ok(data)) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.data = data;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Run an account call; show its outcome and reload.
    fn act<F>(&mut self, done: &'static str, window: &mut Window, cx: &mut Context<Self>, f: F)
    where
        F: FnOnce(Arc<accord_core::Account>) -> futures::future::BoxFuture<'static, accord_core::Result<()>>
            + Send
            + 'static,
    {
        let Some(id) = self.account else { return };
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move { f(mgr.account(&id)?).await });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.notice = Some(match res {
                    Some(Ok(())) => done.to_owned(),
                    Some(Err(e)) => format!("Couldn't do that: {e}"),
                    None => "Couldn't do that".into(),
                });
                this.load(window, cx);
            });
        })
        .detach();
    }

    fn account_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.accounts.len() < 2 {
            return None;
        }
        let this = cx.entity().downgrade();
        let options: Vec<(String, String)> =
            self.accounts.iter().map(|a| (a.meta.id.to_string(), a.meta.label.clone())).collect();
        Some(
            ConnectedButtonGroup::new("settings-account", "Account")
                .options(options)
                .selected(self.account.map(|a| a.to_string()).unwrap_or_default())
                .on_change(move |v, window, cx| {
                    let v = v.to_string();
                    let _ = this.update(cx, |this, cx| {
                        this.account = this.accounts.iter().find(|a| a.meta.id.to_string() == v).map(|a| a.meta.id);
                        this.data = AccountData::default();
                        this.load(window, cx);
                        cx.notify();
                    });
                })
                .into_any_element(),
        )
    }

    // ---- sections ----------------------------------------------------------------------------

    fn accounts_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap(px(16.));
        let n = self.accounts.len();
        for (i, a) in self.accounts.iter().enumerate() {
            let id = a.meta.id;
            let selected = Some(id) == self.account;
            let status = match &a.state {
                AccountState::Syncing => "Online",
                AccountState::Initialising => "Connecting",
                AccountState::Offline => "Offline",
                AccountState::NeedsReauth { .. } => "Needs to sign in again",
                AccountState::Disabled => "Paused",
                AccountState::Error(_) => "Error",
            };
            let mut card = div()
                .id(SharedString::from(format!("acct-{id}")))
                .p(px(16.))
                .rounded(px(24.))
                .bg(c(SURFACE_HI))
                .flex()
                .flex_col()
                .gap(px(12.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.account != Some(id) {
                        this.account = Some(id);
                        this.load(window, cx);
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(div().size(px(14.)).rounded_full().bg(hex(a.meta.color & 0xFFFFFF)))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(typo(div(), TypeRole::TitleMedium).child(a.meta.label.clone()))
                                .child(
                                    typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall)
                                        .child(format!("{} · {status}", a.meta.user_id)),
                                ),
                        )
                        .child(
                            IconButton::new(SharedString::from(format!("up-{id}")), sym("arrow_upward"), "Move up")
                                .disabled(i == 0)
                                .on_click(
                                    cx.listener(move |this, _, window, cx| this.move_account(id, -1, window, cx)),
                                ),
                        )
                        .child(
                            IconButton::new(
                                SharedString::from(format!("down-{id}")),
                                sym("arrow_downward"),
                                "Move down",
                            )
                            .disabled(i + 1 == n)
                            .on_click(cx.listener(move |this, _, window, cx| this.move_account(id, 1, window, cx))),
                        ),
                );
            if selected {
                let enabled = a.meta.enabled;
                card = card
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().child(TextField::new("acct-label", &self.label).outlined().label("Name in Accord").w_full()))
                            .child(MaterialButton::new("acct-label-save").variant(ButtonVariant::Tonal).child("Rename").on_click(
                                cx.listener(move |this, _, window, cx| {
                                    let label = this.label.read(cx).value().trim().to_owned();
                                    this.update_meta(id, window, cx, move |m| m.label = label);
                                }),
                            )),
                    )
                    .child(div().flex().gap(px(8.)).children(ACCOUNT_COLORS.iter().map(|col| {
                        let col = *col;
                        let current = a.meta.color & 0xFFFFFF == col;
                        div()
                            .id(SharedString::from(format!("acol-{col:06x}")))
                            .size(px(28.))
                            .rounded_full()
                            .bg(hex(col))
                            .cursor_pointer()
                            .when(current, |d| d.border_2().border_color(c(ON)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.update_meta(id, window, cx, move |m| m.color = 0xFF00_0000 | col);
                            }))
                    })))
                    .child(typo(div().text_color(c(PRIMARY)), TypeRole::TitleSmall).child("Notifications from this account"))
                    .child({
                        use accord_store::NotificationOverride as N;
                        let this = cx.entity().downgrade();
                        ConnectedButtonGroup::new("acct-notify", "Notifications from this account")
                            .options([("default", "All"), ("mentions", "Mentions only"), ("off", "Off")])
                            .selected(match a.meta.notifications {
                                N::Default => "default",
                                N::MentionsOnly => "mentions",
                                N::Off => "off",
                            })
                            .full_width()
                            .on_change(move |v, window, cx| {
                                let n = match v.as_ref() {
                                    "mentions" => N::MentionsOnly,
                                    "off" => N::Off,
                                    _ => N::Default,
                                };
                                let _ = this.update(cx, |this, cx| this.update_meta(id, window, cx, move |m| m.notifications = n));
                            })
                    })
                    .child(
                        ListItem::new("acct-enabled", "Keep this account signed in and syncing")
                            .supporting("Paused accounts keep their data but don't sync or notify")
                            .trailing(ListTrailing::Switch(enabled))
                            .container(SURFACE_HIER)
                            .segment([true; 4])
                            .on_click({
                                let this = cx.entity().downgrade();
                                move |_, window, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        let mgr = this.mgr.clone();
                                        this.spawn_mgr("Updated", window, cx, move || {
                                            Box::pin(async move { mgr.set_enabled(&id, !enabled).await })
                                        });
                                    });
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .when_some(self.data.manage_url.clone(), |d, url| {
                                d.child(
                                    MaterialButton::new("acct-manage")
                                        .variant(ButtonVariant::Tonal)
                                        .icon(sym("open_in_new"))
                                        .child("Manage account online")
                                        .on_click(move |_, _, cx| cx.open_url(&url)),
                                )
                            })
                            .child(
                                MaterialButton::new("acct-verify")
                                    .variant(ButtonVariant::Tonal)
                                    .icon(sym("verified_user"))
                                    .child("Verify this device")
                                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(SettingsEvent::Verify(id)))),
                            )
                            .child(
                                MaterialButton::new("acct-remove")
                                    .variant(ButtonVariant::Outlined)
                                    .icon(sym("logout"))
                                    .child("Sign out and remove")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.confirm = Some((
                                            "Sign this account out and remove it from Accord? Its local data is deleted. \
                                             Without a recovery key, encrypted history may be unreadable after you sign in again."
                                                .into(),
                                            Box::new(move |this, window, cx| {
                                                let mgr = this.mgr.clone();
                                                this.account = None;
                                                this.spawn_mgr("Signed out", window, cx, move || {
                                                    Box::pin(async move { mgr.remove(&id, true).await })
                                                });
                                            }),
                                        ));
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            col = col.child(card);
        }
        col.child(
            MaterialButton::new("acct-add")
                .variant(ButtonVariant::Filled)
                .icon(sym("person_add"))
                .child("Add an account")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::AddAccount))),
        )
        .into_any_element()
    }

    /// A call on the account manager (not one account); reloads afterwards.
    fn spawn_mgr(
        &mut self,
        done: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce() -> futures::future::BoxFuture<'static, accord_core::Result<()>> + Send + 'static,
    ) {
        let task = on_backend(&self.rt, async move { f().await });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.notice = Some(match res {
                    Some(Ok(())) => done.to_owned(),
                    Some(Err(e)) => format!("Couldn't do that: {e}"),
                    None => "Couldn't do that".into(),
                });
                if this.account.is_none() {
                    this.account = this.mgr.summaries().first().map(|a| a.meta.id);
                }
                this.load(window, cx);
            });
        })
        .detach();
    }

    fn update_meta(
        &mut self,
        id: AccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut accord_store::AccountMeta) + Send + 'static,
    ) {
        let mgr = self.mgr.clone();
        self.spawn_mgr("Saved", window, cx, move || Box::pin(async move { mgr.update_meta(&id, f).await.map(|_| ()) }));
    }

    fn move_account(&mut self, id: AccountId, by: i32, window: &mut Window, cx: &mut Context<Self>) {
        let mut ids: Vec<AccountId> = self.accounts.iter().map(|a| a.meta.id).collect();
        let Some(i) = ids.iter().position(|x| *x == id) else { return };
        let j = i as i32 + by;
        if j < 0 || j as usize >= ids.len() {
            return;
        }
        ids.swap(i, j as usize);
        let mgr = self.mgr.clone();
        self.spawn_mgr("Reordered", window, cx, move || Box::pin(async move { mgr.reorder(&ids).await }));
    }

    fn profile_section(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .children(self.account_picker(cx))
            .child(TextField::new("profile-name", &self.display_name).outlined().label("Display name").w_full())
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        MaterialButton::new("profile-save").variant(ButtonVariant::Filled).child("Save name").on_click(
                            cx.listener(|this, _, window, cx| {
                                let name = this.display_name.read(cx).value().trim().to_owned();
                                this.act("Name changed", window, cx, move |a| {
                                    Box::pin(async move {
                                        a.set_display_name(Some(&name).filter(|n| !n.is_empty()).map(|s| s.as_str()))
                                            .await
                                    })
                                });
                            }),
                        ),
                    )
                    .child(
                        MaterialButton::new("profile-avatar")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("image"))
                            .child("Change picture")
                            .on_click(cx.listener(|_, _, window, cx| {
                                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some("Use as your picture".into()),
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    if let Ok(Ok(Some(mut paths))) = rx.await {
                                        if let Some(path) = paths.pop() {
                                            let _ = this.update_in(cx, |this, window, cx| {
                                                this.act("Picture changed", window, cx, move |a| {
                                                    Box::pin(async move { a.set_own_avatar(&path).await })
                                                });
                                            });
                                        }
                                    }
                                })
                                .detach();
                            })),
                    ),
            )
            .child(self.account_controls(cx))
            .into_any_element()
    }

    /// Password and deactivation. Browser-signed-in accounts (MAS) do both on the account page.
    fn account_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let heading = |t: &str| typo(div().pt(px(8.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child(t.to_owned());
        if let Some(url) = self.data.manage_url.clone() {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(heading("Account"))
                .child(
                    typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                        .child("Your password, email, phone and account closure are on your server's account page."),
                )
                .child(
                    MaterialButton::new("profile-manage")
                        .variant(ButtonVariant::Tonal)
                        .icon(sym("open_in_new"))
                        .child("Open account page")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .into_any_element();
        }
        let erase = self.erase;
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(heading("Password"))
            .child(TextField::new("pw-current", &self.password).outlined().label("Current password").w_full())
            .child(TextField::new("pw-new", &self.new_password).outlined().label("New password").w_full())
            .child(TextField::new("pw-new2", &self.new_password2).outlined().label("New password again").w_full())
            .child(div().flex().child(
                MaterialButton::new("pw-change").variant(ButtonVariant::Filled).child("Change password").on_click(
                    cx.listener(|this, _, window, cx| {
                        let current = this.password.read(cx).value().to_string();
                        let (new, again) = (
                            this.new_password.read(cx).value().to_string(),
                            this.new_password2.read(cx).value().to_string(),
                        );
                        if new.is_empty() || new != again {
                            this.notice = Some("The new passwords don't match.".into());
                            cx.notify();
                            return;
                        }
                        for f in [&this.password, &this.new_password, &this.new_password2] {
                            f.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        this.act("Password changed", window, cx, move |a| {
                            Box::pin(async move { a.change_password(&current, &new).await })
                        });
                    }),
                ),
            ))
            .child(heading("Close account"))
            .child(
                ListItem::new("deact-erase", "Also erase my messages")
                    .supporting("Asks the server to hide what you sent from people who join later")
                    .trailing(ListTrailing::Switch(erase))
                    .container(SURFACE_HI)
                    .segment([true; 4])
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.erase = !this.erase;
                        cx.notify();
                    })),
            )
            .child(
                div().flex().child(
                    MaterialButton::new("deact")
                        .variant(ButtonVariant::Outlined)
                        .icon(sym("person_remove"))
                        .child("Deactivate account")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm = Some((
                                "Deactivate this account for good? Nobody can sign in to it again, and its address \
                                 can't be reused. Uses the current password above."
                                    .into(),
                                Box::new(|this, window, cx| {
                                    let (Some(id), pass, erase) =
                                        (this.account, this.password.read(cx).value().to_string(), this.erase)
                                    else {
                                        return;
                                    };
                                    this.password.update(cx, |s, cx| s.set_value("", window, cx));
                                    let mgr = this.mgr.clone();
                                    this.account = None;
                                    this.spawn_mgr("Account deactivated", window, cx, move || {
                                        Box::pin(async move {
                                            mgr.account(&id)?.deactivate(&pass, erase).await?;
                                            // The server already ended every session.
                                            mgr.remove(&id, false).await
                                        })
                                    });
                                }),
                            ));
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// Start encryption over: new identity, backup and recovery key.
    fn reset_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.account else { return };
        let (mgr, pass) = (self.mgr.clone(), self.password.read(cx).value().to_string());
        self.password.update(cx, |s, cx| s.set_value("", window, cx));
        let (url_tx, url_rx) = futures::channel::oneshot::channel::<String>();
        let task = on_backend(&self.rt, async move {
            let a = mgr.account(&id)?;
            a.reset_identity(Some(&pass), move |url| {
                let _ = url_tx.send(url);
            })
            .await
        });
        self.notice = Some("Resetting encryption…".into());
        cx.spawn(async move |this, cx| {
            if let Ok(url) = url_rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some("Approve the reset on the page that opened (within two minutes).".into());
                    cx.open_url(&url);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Some(Ok(key)) => {
                        this.notice = Some("Encryption reset. Verify your other devices again.".into());
                        this.show_key = Some(key);
                    }
                    Some(Err(e)) => this.notice = Some(format!("Couldn't reset encryption: {e}")),
                    None => {}
                }
                this.load(window, cx);
            });
        })
        .detach();
    }

    fn security_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap(px(12.)).children(self.account_picker(cx));
        let heading = |t: &str| typo(div().pt(px(8.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child(t.to_owned());
        // Status.
        if let Some(s) = &self.data.status {
            let line = |ok: bool, text: &str| {
                typo(div().flex().items_center().gap(px(8.)), TypeRole::BodyMedium)
                    .child(icon(if ok { "check_circle" } else { "error" }, 18., if ok { OK } else { WARN }))
                    .child(text.to_owned())
            };
            col = col
                .child(heading("Status"))
                .child(line(
                    s.device_verified,
                    if s.device_verified { "This device is verified" } else { "This device isn't verified yet" },
                ))
                .child(line(s.backup_enabled, if s.backup_enabled { "Key backup is on" } else { "Key backup is off" }))
                .child(line(
                    s.cross_signing_complete,
                    if s.cross_signing_complete { "Cross-signing is set up" } else { "Cross-signing isn't complete" },
                ));
        }
        let id = self.account;
        col = col
            .child(heading("Verify"))
            .child(
                MaterialButton::new("sec-verify")
                    .variant(ButtonVariant::Tonal)
                    .icon(sym("devices"))
                    .child("Verify with another device")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if let Some(id) = id {
                            cx.emit(SettingsEvent::Verify(id));
                        }
                    })),
            )
            .child(heading("Recovery"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div().flex_1().child(
                            TextField::new("sec-recovery", &self.recovery)
                                .outlined()
                                .label("Recovery key or passphrase")
                                .w_full(),
                        ),
                    )
                    .child(MaterialButton::new("sec-unlock").variant(ButtonVariant::Filled).child("Unlock").on_click(
                        cx.listener(|this, _, window, cx| {
                            let key = this.recovery.read(cx).value().trim().to_owned();
                            this.recovery.update(cx, |s, cx| s.set_value("", window, cx));
                            this.act("Unlocked: encrypted history will load", window, cx, move |a| {
                                Box::pin(async move { a.recover(&key).await })
                            });
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        MaterialButton::new("sec-setup")
                            .variant(ButtonVariant::Tonal)
                            .child("Set up recovery")
                            .on_click(cx.listener(|this, _, window, cx| this.make_key(false, window, cx))),
                    )
                    .child(
                        MaterialButton::new("sec-reset")
                            .variant(ButtonVariant::Outlined)
                            .child("Reset recovery key")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm = Some((
                                    "Make a new recovery key? The old one stops working.".into(),
                                    Box::new(|this, window, cx| this.make_key(true, window, cx)),
                                ));
                                cx.notify();
                            })),
                    )
                    .child(
                        MaterialButton::new("sec-reset-id")
                            .variant(ButtonVariant::Outlined)
                            .icon(sym("restart_alt"))
                            .child("Reset encryption")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm = Some((
                                    "Only if you've lost every other device and your recovery key. You get a new \
                                     identity and recovery key; messages you have no keys for stay unreadable, and \
                                     people who verified you will see a warning. Servers that ask for your password \
                                     use the one under Sessions."
                                        .into(),
                                    Box::new(|this, window, cx| this.reset_identity(window, cx)),
                                ));
                                cx.notify();
                            })),
                    ),
            )
            .child(heading("Room keys"))
            .child(
                TextField::new("sec-pass", &self.passphrase).outlined().label("Passphrase for the key file").w_full(),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        MaterialButton::new("sec-export")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("upload"))
                            .child("Export keys")
                            .on_click(cx.listener(|this, _, window, cx| this.export_keys(window, cx))),
                    )
                    .child(
                        MaterialButton::new("sec-import")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("download"))
                            .child("Import keys")
                            .on_click(cx.listener(|this, _, window, cx| this.import_keys(window, cx))),
                    ),
            )
            .child(heading("Sessions"));
        let n = self.data.devices.len();
        let mut list = div().flex().flex_col().gap(px(2.));
        for (i, d) in self.data.devices.iter().enumerate() {
            let r = |o: bool| px(if o { 16. } else { 4. });
            let corners = list_corners(i, n);
            let when = d
                .last_seen_ms
                .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
                .map(|t| t.with_timezone(&chrono::Local).format("%e %b %Y").to_string())
                .unwrap_or_default();
            let (id1, id2) = (d.id.clone(), d.id.clone());
            let renaming = self.renaming.as_deref() == Some(d.id.as_str());
            let mut row = div()
                .px(px(16.))
                .py(px(10.))
                .bg(c(SURFACE_HI))
                .rounded_tl(r(corners[0]))
                .rounded_tr(r(corners[1]))
                .rounded_br(r(corners[2]))
                .rounded_bl(r(corners[3]))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(icon(if d.current { "computer" } else { "devices" }, 22., ON_VAR));
            row = if renaming {
                row.child(
                    div()
                        .flex_1()
                        .child(TextField::new("rename-field", &self.rename).outlined().label("Session name").w_full()),
                )
                .child(
                    MaterialButton::new("rename-save").variant(ButtonVariant::Tonal).child("Save").on_click(
                        cx.listener(move |this, _, window, cx| {
                            let (name, id) = (this.rename.read(cx).value().trim().to_owned(), id1.clone());
                            this.renaming = None;
                            this.act("Renamed", window, cx, move |a| {
                                Box::pin(async move { a.rename_device(&id, &name).await })
                            });
                        }),
                    ),
                )
            } else {
                let name = d.name.clone().unwrap_or_else(|| d.id.clone());
                let sub = [Some(d.id.clone()), d.last_seen_ip.clone(), Some(when)]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let current = d.current;
                let name2 = name.clone();
                row.child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(typo(div().truncate(), TypeRole::BodyLarge).child(if current {
                            format!("{name} (this one)")
                        } else {
                            name
                        }))
                        .child(typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodySmall).child(sub)),
                )
                .child(IconButton::new(SharedString::from(format!("rename-{}", d.id)), sym("edit"), "Rename").on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.renaming = Some(id1.clone());
                        let n = name2.clone();
                        this.rename.update(cx, |s, cx| s.set_value(n, window, cx));
                        cx.notify();
                    }),
                ))
                .when(!current, |r| {
                    r.child(
                        IconButton::new(SharedString::from(format!("signout-{}", d.id)), sym("logout"), "Sign out")
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.sign_out_device(id2.clone(), window, cx)),
                            ),
                    )
                })
            };
            list = list.child(row);
        }
        col = col.child(list);
        if self.data.manage_url.is_none() {
            col = col.child(
                TextField::new("sec-password", &self.password)
                    .outlined()
                    .label("Password (to sign out sessions or reset encryption)")
                    .w_full(),
            );
        }
        col.into_any_element()
    }

    fn make_key(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.account else { return };
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move {
            let a = mgr.account(&id)?;
            if reset {
                a.reset_recovery_key().await
            } else {
                a.enable_recovery(None).await
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Some(Ok(key)) => this.show_key = Some(key),
                    Some(Err(e)) => this.notice = Some(format!("Couldn't do that: {e}")),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pass = self.passphrase.read(cx).value().to_string();
        if pass.len() < 8 {
            self.notice = Some("Choose a passphrase of at least 8 characters first".into());
            cx.notify();
            return;
        }
        let dir = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(ToOwned::to_owned))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some("accord-room-keys.txt"));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.act("Keys exported", window, cx, move |a| {
                        Box::pin(async move { a.export_room_keys(&path, &pass).await })
                    });
                });
            }
        })
        .detach();
    }

    fn import_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pass = self.passphrase.read(cx).value().to_string();
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(path) = paths.pop() {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.act("Keys imported", window, cx, move |a| {
                            Box::pin(async move { a.import_room_keys(&path, &pass).await })
                        });
                    });
                }
            }
        })
        .detach();
    }

    fn sign_out_device(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(url) = &self.data.manage_url {
            // Browser-managed accounts sign sessions out on the account page.
            cx.open_url(url);
            return;
        }
        let pass = self.password.read(cx).value().to_string();
        self.act("Signed out", window, cx, move |a| {
            Box::pin(
                async move { a.delete_device(&id, Some(&pass).filter(|p| !p.is_empty()).map(|s| s.as_str())).await },
            )
        });
    }

    fn notifications_section(&self, cx: &mut Context<Self>) -> AnyElement {
        use accord_core::RoomNotificationMode as Mode;
        let heading = |t: &str| typo(div().pt(px(8.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child(t.to_owned());
        let dnd = self.mgr.notifications().do_not_disturb();
        let sounds = Prefs::get(cx).notification_sounds;
        let this = cx.entity().downgrade();
        let mode_group = |id: &'static str, one_to_one: bool, current: Option<Mode>| {
            let this = this.clone();
            ConnectedButtonGroup::new(id, "Default")
                .options([("all", "All messages"), ("mentions", "Mentions"), ("mute", "Off")])
                .selected(match current {
                    Some(Mode::MentionsAndKeywordsOnly) => "mentions",
                    Some(Mode::Mute) => "mute",
                    _ => "all",
                })
                .full_width()
                .on_change(move |v, window, cx| {
                    let m = match v.as_ref() {
                        "mentions" => Mode::MentionsAndKeywordsOnly,
                        "mute" => Mode::Mute,
                        _ => Mode::AllMessages,
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.act("Updated", window, cx, move |a| {
                            Box::pin(async move { a.set_default_notification_mode(one_to_one, m).await })
                        });
                    });
                })
        };
        let mut keywords = div().flex().flex_wrap().gap(px(8.));
        for k in &self.data.keywords {
            let k2 = k.clone();
            keywords = keywords.child(InputChip::new(SharedString::from(format!("kw-{k}")), k.clone()).on_click(
                cx.listener(move |this, _, window, cx| {
                    let k = k2.clone();
                    this.act("Keyword removed", window, cx, move |a| {
                        Box::pin(async move { a.remove_keyword(&k).await })
                    });
                }),
            ));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        ListItem::new("n-dnd", "Do not disturb")
                            .supporting("No desktop notifications from any account")
                            .trailing(ListTrailing::Switch(dnd))
                            .container(SURFACE_HI)
                            .segment(list_corners(0, 2))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let n = this.mgr.notifications();
                                n.set_do_not_disturb(!n.do_not_disturb());
                                cx.notify();
                            })),
                    )
                    .child(
                        ListItem::new("n-sounds", "Notification sounds")
                            .trailing(ListTrailing::Switch(sounds))
                            .container(SURFACE_HI)
                            .segment(list_corners(1, 2))
                            .on_click(move |_, window, cx| {
                                Prefs::update(window, cx, |p| p.notification_sounds = !p.notification_sounds)
                            }),
                    ),
            )
            .children(self.account_picker(cx))
            .child(heading("Direct messages"))
            .child(mode_group("n-dm", true, self.data.dm_mode))
            .child(heading("Group rooms"))
            .child(mode_group("n-group", false, self.data.group_mode))
            .child(heading("Keywords"))
            .child(
                typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall)
                    .child("You're notified when these words are mentioned, in any room. Click one to remove it."),
            )
            .child(keywords)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div().flex_1().child(
                            TextField::new("n-keyword", &self.keyword).outlined().label("Add a keyword").w_full(),
                        ),
                    )
                    .child(MaterialButton::new("n-keyword-add").variant(ButtonVariant::Tonal).child("Add").on_click(
                        cx.listener(|this, _, window, cx| {
                            let k = this.keyword.read(cx).value().trim().to_owned();
                            if k.is_empty() {
                                return;
                            }
                            this.keyword.update(cx, |s, cx| s.set_value("", window, cx));
                            this.act("Keyword added", window, cx, move |a| {
                                Box::pin(async move { a.add_keyword(&k).await })
                            });
                        }),
                    )),
            )
            .into_any_element()
    }

    fn appearance_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = Prefs::get(cx).clone();
        let heading = |t: &str| typo(div().pt(px(8.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child(t.to_owned());
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(heading("Theme"))
            .child(
                ConnectedButtonGroup::new("a-theme", "Theme")
                    .options([("dark", "Dark"), ("light", "Light"), ("system", "System")])
                    .selected(match p.theme {
                        ThemeChoice::Dark => "dark",
                        ThemeChoice::Light => "light",
                        ThemeChoice::System => "system",
                    })
                    .full_width()
                    .on_change(|v, window, cx| {
                        let t = match v.as_ref() {
                            "light" => ThemeChoice::Light,
                            "system" => ThemeChoice::System,
                            _ => ThemeChoice::Dark,
                        };
                        Prefs::update(window, cx, |p| p.theme = t);
                    }),
            )
            .child(heading("Accent colour"))
            .child(div().flex().flex_wrap().gap(px(10.)).children(ACCENTS.iter().map(|(seed, name)| {
                let seed = *seed;
                let current = p.accent == seed;
                MaterialTooltip::plain(SharedString::from(format!("accent-tip-{seed:06x}")), *name).trigger(
                    div()
                        .id(SharedString::from(format!("accent-{seed:06x}")))
                        .size(px(36.))
                        .rounded_full()
                        .bg(hex(seed))
                        .cursor_pointer()
                        .when(current, |d| d.border_2().border_color(c(ON)))
                        .on_click(move |_, window, cx| Prefs::update(window, cx, |p| p.accent = seed)),
                )
            })))
            .child(heading("Text size"))
            .child(
                ConnectedButtonGroup::new("a-size", "Text size")
                    .options([("0.9", "Smaller"), ("1", "Default"), ("1.1", "Larger"), ("1.25", "Largest")])
                    .selected(match p.text_scale {
                        s if s < 0.95 => "0.9",
                        s if s < 1.05 => "1",
                        s if s < 1.2 => "1.1",
                        _ => "1.25",
                    })
                    .full_width()
                    .on_change(|v, window, cx| {
                        let s: f32 = v.parse().unwrap_or(1.);
                        Prefs::update(window, cx, |p| p.text_scale = s);
                    }),
            )
            .child(heading("Messages"))
            .child(
                ConnectedButtonGroup::new("a-layout", "Message layout")
                    .options([("bubbles", "Bubbles"), ("compact", "Compact")])
                    .selected(if p.layout == Layout::Bubbles { "bubbles" } else { "compact" })
                    .full_width()
                    .on_change(|v, window, cx| {
                        let l = if v.as_ref() == "compact" { Layout::Compact } else { Layout::Bubbles };
                        Prefs::update(window, cx, |p| p.layout = l);
                    }),
            )
            .into_any_element()
    }

    fn chat_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = Prefs::get(cx).clone();
        // Six switches in one segmented group.
        let toggle = |id: &'static str, title: &'static str, sub: &'static str, on: bool, f: fn(&mut Prefs)| {
            let i = ["c-previews", "c-images", "c-receipts", "c-private", "c-typing"].iter().position(|x| *x == id);
            ListItem::new(id, title)
                .supporting(sub)
                .trailing(ListTrailing::Switch(on))
                .container(SURFACE_HI)
                .segment(list_corners(i.unwrap_or(0), 6))
                .on_click(move |_, window, cx| Prefs::update(window, cx, f))
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(toggle(
                "c-previews",
                "Link previews",
                "Show a card for web links in messages",
                p.url_previews,
                |p| p.url_previews = !p.url_previews,
            ))
            .child(toggle(
                "c-images",
                "Load images automatically",
                "Otherwise, click an image to load it",
                p.autoload_images,
                |p| p.autoload_images = !p.autoload_images,
            ))
            .child(toggle("c-receipts", "Show read receipts", "Who has read up to a message", p.show_receipts, |p| {
                p.show_receipts = !p.show_receipts
            }))
            .child(toggle(
                "c-private",
                "Private read receipts",
                "Others don't see what you've read",
                p.private_receipts,
                |p| p.private_receipts = !p.private_receipts,
            ))
            .child(toggle(
                "c-typing",
                "Send typing notifications",
                "Let others see when you're typing",
                p.send_typing,
                |p| p.send_typing = !p.send_typing,
            ))
            .child({
                let on = p.share_presence;
                ListItem::new("c-presence", "Share online status")
                    .supporting("Show people when you're online, on servers that support it")
                    .trailing(ListTrailing::Switch(on))
                    .container(SURFACE_HI)
                    .segment(list_corners(5, 6))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        Prefs::update(window, cx, |p| p.share_presence = !on);
                        let mgr = this.mgr.clone();
                        this.rt.spawn(async move {
                            for a in mgr.accounts() {
                                let _ = a.set_presence(!on).await;
                            }
                        });
                    }))
            });
        // Ignored people, per account.
        col = col
            .child(
                typo(div().pt(px(18.)).pb(px(2.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child("Ignored people"),
            )
            .children(self.account_picker(cx));
        if self.data.ignored.is_empty() {
            col =
                col.child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child("You aren't ignoring anyone."));
        }
        let n = self.data.ignored.len();
        for (i, u) in self.data.ignored.iter().enumerate() {
            let u2 = u.clone();
            col = col.child(
                ListItem::new(SharedString::from(format!("ign-{u}")), u.clone())
                    .trailing_text("Stop ignoring")
                    .container(SURFACE_HI)
                    .segment(list_corners(i, n))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let u = u2.clone();
                        this.act("No longer ignored", window, cx, move |a| {
                            Box::pin(async move { a.unignore_user(&u).await })
                        });
                    })),
            );
        }
        col.into_any_element()
    }

    fn shortcuts_section(&self) -> AnyElement {
        const KEYS: [(&str, &str); 10] = [
            ("Ctrl+K", "Jump to a conversation (any account)"),
            ("Enter", "Send"),
            ("Shift+Enter", "New line"),
            ("Up", "Edit your last message (empty composer)"),
            ("Escape", "Cancel reply or edit; close popups"),
            ("Tab", "Accept an autocomplete suggestion"),
            ("Ctrl+V", "Paste an image to send it"),
            ("@ / # / :", "Autocomplete people, rooms and emoji"),
            ("/", "Slash commands (type /help)"),
            ("Right-click", "Room and message menus"),
        ];
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(KEYS.iter().enumerate().map(|(i, (k, what))| {
                let r = |o: bool| px(if o { 16. } else { 4. });
                let corners = list_corners(i, KEYS.len());
                div()
                    .px(px(16.))
                    .py(px(10.))
                    .bg(c(SURFACE_HI))
                    .rounded_tl(r(corners[0]))
                    .rounded_tr(r(corners[1]))
                    .rounded_br(r(corners[2]))
                    .rounded_bl(r(corners[3]))
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(
                        typo(div().w(px(120.)).font_family("monospace").text_color(c(PRIMARY)), TypeRole::LabelLarge)
                            .child(*k),
                    )
                    .child(typo(div(), TypeRole::BodyMedium).child(*what))
            }))
            .into_any_element()
    }

    fn about_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let data = self.mgr.config().paths.data.clone();
        let logs = self.mgr.config().paths.log_dir();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(typo(div(), TypeRole::HeadlineSmall).child(format!("Accord {}", env!("CARGO_PKG_VERSION"))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child({
                        let on = Prefs::get(cx).autostart;
                        ListItem::new("about-autostart", "Start Accord when you log in")
                            .trailing(ListTrailing::Switch(on))
                            .container(SURFACE_HI)
                            .segment(list_corners(0, 2))
                            .on_click(|_, window, cx| Prefs::update(window, cx, |p| p.autostart = !p.autostart))
                    })
                    .child({
                        let on = Prefs::get(cx).start_minimised;
                        ListItem::new("about-minimised", "Start minimised")
                            .supporting("Open in the background; the tray icon brings it back")
                            .trailing(ListTrailing::Switch(on))
                            .container(SURFACE_HI)
                            .segment(list_corners(1, 2))
                            .on_click(|_, window, cx| {
                                Prefs::update(window, cx, |p| p.start_minimised = !p.start_minimised)
                            })
                    }),
            )
            .child(
                typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                    .child("A Material 3 Matrix client for several accounts at once, with Beeper bridges built in."),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(
                        MaterialButton::new("about-data")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("folder_open"))
                            .child("Open data folder")
                            .on_click(move |_, _, _| {
                                let _ = open::that_detached(&data);
                            }),
                    )
                    .child(
                        MaterialButton::new("about-logs")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("description"))
                            .child("Open logs")
                            .on_click(move |_, _, _| {
                                let _ = std::fs::create_dir_all(&logs);
                                let _ = open::that_detached(&logs);
                            }),
                    )
                    .child(
                        MaterialButton::new("about-bug")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("bug_report"))
                            .child("Report a bug")
                            .on_click(|_, _, cx| cx.open_url("https://github.com/dim-ghub/Accord/issues/new")),
                    )
                    .child(
                        MaterialButton::new("about-cache")
                            .variant(ButtonVariant::Outlined)
                            .icon(sym("cleaning_services"))
                            .child("Clear image cache")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let cache = this.mgr.config().paths.cache.clone();
                                let removed = std::fs::read_dir(&cache)
                                    .map(|dir| {
                                        dir.flatten()
                                            .filter(|e| e.path().join("media").exists())
                                            .filter_map(|e| std::fs::remove_dir_all(e.path().join("media")).ok())
                                            .count()
                                    })
                                    .unwrap_or(0);
                                this.notice = Some(if removed > 0 {
                                    "Image cache cleared".into()
                                } else {
                                    "Nothing to clear".into()
                                });
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut nav = div().w(px(232.)).flex_none().p(px(12.)).flex().flex_col().gap(px(4.));
        for (s, ic, name) in SECTIONS {
            let selected = s == self.section;
            nav = nav.child(
                div()
                    .id(SharedString::from(format!("nav-{name}")))
                    .h(px(48.))
                    .px(px(16.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(c(ColorRole::SECONDARY_CONTAINER)))
                    .hover(|d| d.bg(c(SURFACE_HIER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = s;
                        this.notice = None;
                        cx.notify();
                    }))
                    .child(icon(ic, 22., if selected { ColorRole::ON_SECONDARY_CONTAINER } else { ON_VAR }))
                    .child(typo(div(), TypeRole::LabelLarge).child(name)),
            );
        }
        let title = SECTIONS.iter().find(|(s, _, _)| *s == self.section).map(|(_, _, n)| *n).unwrap_or_default();
        let body = match self.section {
            Section::Accounts => self.accounts_section(cx),
            Section::Profile => self.profile_section(cx),
            Section::Security => self.security_section(cx),
            Section::Notifications => self.notifications_section(cx),
            Section::Appearance => self.appearance_section(cx),
            Section::Chat => self.chat_section(cx),
            Section::Shortcuts => self.shortcuts_section(),
            Section::About => self.about_section(cx),
        };
        let key_dialog = self.show_key.clone().map(|key| {
            let copy = key.clone();
            MaterialDialog::new("recovery-key")
                .modal(true)
                .width(480.)
                .headline("Your recovery key")
                .supporting_text("Keep it somewhere safe, like a password manager. It unlocks your encrypted history on new devices.")
                .content(
                    div().mx(px(24.)).p(px(12.)).rounded(px(12.)).bg(c(SURFACE_HIER)).font_family("monospace").text_size(px(15.)).child(key),
                )
                .action(MaterialButton::new("key-copy").variant(ButtonVariant::Text).child("Copy").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                }))
                .action(MaterialButton::new("key-done").variant(ButtonVariant::Filled).child("I've saved it").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.show_key = None;
                        cx.notify();
                    },
                )))
        });
        let confirm = self.confirm.as_ref().map(|(q, _)| {
            MaterialDialog::new("settings-confirm")
                .modal(true)
                .width(420.)
                .headline("Are you sure?")
                .supporting_text(q.clone())
                .action(MaterialButton::new("sc-no").variant(ButtonVariant::Text).child("Cancel").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.confirm = None;
                        cx.notify();
                    }),
                ))
                .action(MaterialButton::new("sc-yes").variant(ButtonVariant::Filled).child("Continue").on_click(
                    cx.listener(|this, _, window, cx| {
                        if let Some((_, f)) = this.confirm.take() {
                            f(this, window, cx);
                        }
                        cx.notify();
                    }),
                ))
        });
        div()
            .size_full()
            .flex()
            .rounded(px(28.))
            .bg(c(SURFACE))
            .child(nav)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(64.))
                            .flex_none()
                            .px(px(24.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(typo(div(), TypeRole::HeadlineSmall).child(title))
                            .child(
                                IconButton::new("settings-close", sym("close"), "Close")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .px(px(24.))
                            .pb(px(24.))
                            .child(
                                div()
                                    .max_w(px(720.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(16.))
                                    .children(self.notice.clone().map(|n| {
                                        typo(
                                            div()
                                                .p(px(12.))
                                                .rounded(px(16.))
                                                .bg(c(PRIMARY_CONT))
                                                .text_color(c(ON_PRIMARY_CONT)),
                                            TypeRole::BodyMedium,
                                        )
                                        .child(n)
                                    }))
                                    .child(body),
                            ),
                    ),
            )
            .children(key_dialog)
            .children(confirm)
    }
}
