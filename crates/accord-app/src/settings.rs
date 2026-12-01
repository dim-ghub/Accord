//! The Settings page: accounts, profile, encryption and sessions, notifications, appearance,
//! chat behaviour, keyboard shortcuts and about.

use std::{rc::Rc, sync::Arc};

use accord_core::{AccountId, AccountManager, AccountState, AccountSummary, DeviceInfo, EncryptionStatus};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, SharedString, Window};
use gpui_kit::component::input::InputState;
use gpui_kit_material::{
    prelude::*,
    tokens::{
        shape::{list_corners, OuterCorners},
        typography::TypeRole,
    },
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
    /// Sign in a new device by scanning its QR code (Android).
    LinkDevice(AccountId),
    /// Open a chat (a bridge bot's, after a connection command).
    OpenRoom(accord_core::RoomKey),
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Accounts,
    Profile,
    Connections,
    Security,
    Notifications,
    Voice,
    Appearance,
    Chat,
    Shortcuts,
    Application,
    About,
}

/// Account colours offered for the rail dots and tags.
const ACCOUNT_COLORS: [u32; 8] = [0x9C8CFF, 0x5BC0EB, 0x43A047, 0xF9A825, 0xF4511E, 0xE91E63, 0x26A69A, 0x8D6E63];

/// What Settings loaded for the selected account.
#[derive(Default)]
struct AccountData {
    status: Option<EncryptionStatus>,
    devices: Vec<DeviceInfo>,
    keywords: Vec<String>,
    manage_url: Option<String>,
    ignored: Vec<String>,
    /// Beeper: each network's bridge and its logins.
    bridges: Option<Vec<accord_core::BridgeStatus>>,
    /// Your custom status message (presence `status_msg`).
    status_msg: Option<String>,
    /// Ignore invites from people who don't share a room with you.
    ignore_unknown_invites: bool,
    /// Subscribed Mjolnir / Draupnir moderation policy lists.
    policy_lists: Vec<accord_core::ModerationPolicyList>,
    /// Granular Matrix push rules snapshot.
    push_rules: accord_core::PushRuleSnapshot,
}

pub struct SettingsView {
    mgr: Arc<AccountManager>,
    /// The section list's and the page's scroll positions (for their edge fades).
    nav_scroll: gpui::ScrollHandle,
    page_scroll: gpui::ScrollHandle,
    rt: Handle,
    section: Section,
    accounts: Vec<AccountSummary>,
    account: Option<AccountId>,
    data: AccountData,
    notice: Option<String>,
    /// Voice & video: microphones and speakers (loaded off the UI thread), and the running
    /// microphone test.
    audio_devices: Option<(Vec<String>, Vec<String>)>,
    mic_test: Option<crate::audio::Recorder>,
    /// A recovery key to show once (set up / reset).
    show_key: Option<String>,
    label: Entity<InputState>,
    display_name: Entity<InputState>,
    status_msg: Entity<InputState>,
    recovery: Entity<InputState>,
    /// App lock: a new PIN and its confirmation.
    lock_pin: Entity<InputState>,
    lock_pin2: Entity<InputState>,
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
    /// The session whose menu is open.
    session_menu: Option<String>,
    /// Enhanced Session Manager: show only sessions inactive for >90 days.
    sessions_inactive_only: bool,
    /// Enhanced Session Manager: selected device IDs for bulk sign-out.
    selected_sessions: std::collections::HashSet<String>,
    /// Room ID or alias input for subscribing to a moderation policy list.
    policy_list_input: Entity<InputState>,
    /// Filters the navigation.
    search: Entity<InputState>,
    /// Filters the Keyboard Shortcuts reference page.
    shortcuts_search: Entity<InputState>,
    /// Cached storage & cache disk usage breakdown (computed on demand / after clear).
    storage: Option<StorageBreakdown>,
    /// On compact/phone screens, whether we've drilled into a section detail page.
    mobile_detail: bool,
    /// Lampcord Phoenix push/pop transition progress for mobile settings (entering_detail, start).
    detail_anim: Option<(bool, std::time::Instant)>,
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
            nav_scroll: gpui::ScrollHandle::new(),
            page_scroll: gpui::ScrollHandle::new(),
            rt,
            section: Section::Accounts,
            accounts,
            account,
            data: AccountData::default(),
            notice: None,
            audio_devices: None,
            mic_test: None,
            show_key: None,
            label: input(cx, window),
            display_name: input(cx, window),
            status_msg: input(cx, window),
            recovery: input(cx, window),
            lock_pin: cx.new(|cx| InputState::new(window, cx).masked(true)),
            lock_pin2: cx.new(|cx| InputState::new(window, cx).masked(true)),
            passphrase: cx.new(|cx| InputState::new(window, cx).masked(true)),
            keyword: input(cx, window),
            password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            new_password: cx.new(|cx| InputState::new(window, cx).masked(true)),
            new_password2: cx.new(|cx| InputState::new(window, cx).masked(true)),
            erase: false,
            rename: input(cx, window),
            renaming: None,
            confirm: None,
            session_menu: None,
            sessions_inactive_only: false,
            selected_sessions: std::collections::HashSet::new(),
            policy_list_input: cx.new(|cx| InputState::new(window, cx).placeholder(tr("#list:server or !room:server"))),
            search: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Search settings"))),
            shortcuts_search: cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter shortcuts"))),
            storage: None,
            mobile_detail: false,
            detail_anim: None,
            mgr,
        };
        cx.observe(&this.search, |_, _, cx| cx.notify()).detach();
        cx.observe(&this.shortcuts_search, |_, _, cx| cx.notify()).detach();
        this.load(window, cx);
        this
    }

    /// Step back inside Settings (closing a confirmation/key dialog, or returning from a mobile
    /// section detail page to the category list). Returns `false` if Settings itself should close.
    pub fn go_back(&mut self, compact: bool, cx: &mut Context<Self>) -> bool {
        if self.confirm.take().is_some() || self.show_key.take().is_some() {
            cx.notify();
            return true;
        }
        if compact && self.mobile_detail {
            self.mobile_detail = false;
            self.detail_anim = Some((false, std::time::Instant::now()));
            self.notice = None;
            cx.notify();
            return true;
        }
        false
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
                manage_url: a.account_management_url().await,
                bridges: if a.meta().kind == accord_store::AccountKind::Beeper {
                    Some(a.bridge_states().await.unwrap_or_default())
                } else {
                    None
                },
                ignored: a.ignored_users(),
                status_msg: a.own_status_message().await,
                ignore_unknown_invites: a.ignore_unknown_invites().await,
                policy_lists: a.moderation_policy_lists().await,
                push_rules: a.push_rules().await,
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(Ok(data)) = task.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    let status = data.status_msg.clone().unwrap_or_default();
                    this.status_msg.update(cx, |s, cx| s.set_value(status, window, cx));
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

    // ---- sections ----------------------------------------------------------------------------

    /// Which account a per-account page is about (only with more than one account).
    fn account_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.accounts.len() < 2 {
            return None;
        }
        let this = cx.entity().downgrade();
        let options: Vec<(String, String)> =
            self.accounts.iter().map(|a| (a.meta.id.to_string(), a.meta.label.clone())).collect();
        let picker = ConnectedButtonGroup::new("settings-account", "Account")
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
            });
        Some(group(
            None,
            vec![card(
                "picker-card",
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(title_text("Account").flex_1())
                    .child(picker)
                    .into_any_element(),
            )],
        ))
    }

    fn accounts_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = Vec::new();
        for a in &self.accounts {
            let id = a.meta.id;
            let status = match &a.state {
                AccountState::Syncing => "Online",
                AccountState::Initialising => "Connecting",
                AccountState::Offline => "Offline",
                AccountState::NeedsReauth { .. } => "Needs to sign in again",
                AccountState::Disabled => "Paused",
                AccountState::Error(_) => "Error",
            };
            rows.push(
                Row::new(format!("acct-{id}"), a.meta.label.clone())
                    .tint("person", tint_for(a.meta.color))
                    .desc(format!("{} · {status}", a.meta.user_id))
                    .selected(Some(id) == self.account)
                    .on_click(handler(cx, move |this, window, cx| {
                        if this.account != Some(id) {
                            this.account = Some(id);
                            this.load(window, cx);
                            cx.notify();
                        }
                    })),
            );
        }
        rows.push(
            Row::new("acct-add", "Add an account")
                .icon("person_add")
                .desc("Matrix, matrix.org or Beeper")
                .chevron()
                .on_click(handler(cx, |_, _, cx| cx.emit(SettingsEvent::AddAccount))),
        );
        let mut page = page().child(group(Some("Your accounts"), rows));

        let Some(a) = self.summary() else { return page.into_any_element() };
        let id = a.meta.id;
        let enabled = a.meta.enabled;
        let color = a.meta.color & 0xFFFFFF;
        let rename = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .child(TextField::new("acct-label", &self.label).outlined().label(tr("Name in Accord")).w_full()),
            )
            .child(MaterialButton::new("acct-label-save").variant(ButtonVariant::Tonal).child(tr("Rename")).on_click(
                cx.listener(move |this, _, window, cx| {
                    let label = this.label.read(cx).value().trim().to_owned();
                    this.update_meta(id, window, cx, move |m| m.label = label);
                }),
            ));
        let swatches = div().flex().gap(px(8.)).children(ACCOUNT_COLORS.iter().map(|col| {
            let col = *col;
            div()
                .id(SharedString::from(format!("acol-{col:06x}")))
                .accessible(gpui::Role::Button, "Account colour")
                .size(px(28.))
                .rounded_full()
                .bg(hex(col))
                .cursor_pointer()
                .when(color == col, |d| d.border_2().border_color(c(ON)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.update_meta(id, window, cx, move |m| m.color = 0xFF00_0000 | col);
                }))
        }));
        let notify = {
            use accord_store::NotificationOverride as N;
            let this = cx.entity().downgrade();
            ConnectedButtonGroup::new("acct-notify", "Notifications from this account")
                .options([("default", tr("All")), ("mentions", tr("Mentions only")), ("off", tr("Off"))])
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
        };
        let mut rows = vec![
            card("acct-rename", rename.into_any_element()),
            choice_card("acct-colour", "Colour", "Its dot on the rail and in lists", swatches.into_any_element()),
            choice_card(
                "acct-notify-card",
                "Notifications",
                "From every room of this account",
                notify.into_any_element(),
            ),
            switch_row(
                "acct-enabled",
                "Keep signed in and syncing",
                Some("Paused accounts keep their data but don't sync or notify"),
                enabled,
                handler(cx, move |this, window, cx| {
                    let mgr = this.mgr.clone();
                    this.spawn_mgr("Updated", window, cx, move || {
                        Box::pin(async move { mgr.set_enabled(&id, !enabled).await })
                    });
                }),
            ),
        ];
        // Order on the rail and in lists.
        let pos = self.accounts.iter().position(|x| x.meta.id == id).unwrap_or(0);
        if pos > 0 {
            rows.push(
                Row::new("acct-up", "Move up")
                    .icon("arrow_upward")
                    .desc("Earlier on the rail and in lists")
                    .on_click(handler(cx, move |this, window, cx| this.move_account(id, -1, window, cx))),
            );
        }
        if pos + 1 < self.accounts.len() {
            rows.push(
                Row::new("acct-down", "Move down")
                    .icon("arrow_downward")
                    .desc("Later on the rail and in lists")
                    .on_click(handler(cx, move |this, window, cx| this.move_account(id, 1, window, cx))),
            );
        }
        if let Some(url) = self.data.manage_url.clone() {
            rows.push(
                Row::new("acct-manage", "Manage account online")
                    .icon("open_in_new")
                    .desc("Your server's account page")
                    .chevron()
                    .on_click(Rc::new(move |_, cx| cx.open_url(&url))),
            );
        }
        rows.push(
            Row::new("acct-verify", "Verify this device")
                .icon("verified_user")
                .desc("Compare emojis or scan a QR code with another device")
                .chevron()
                .on_click(handler(cx, move |_, _, cx| cx.emit(SettingsEvent::Verify(id)))),
        );
        rows.push(
            Row::new("acct-remove", "Sign out and remove")
                .icon("logout")
                .desc("Deletes this account's local data")
                .danger()
                .on_click(handler(cx, move |this, _, cx| {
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
        );
        page = page.child(group(Some(&a.meta.label), rows));
        page.into_any_element()
    }

    fn profile_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let name = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().child(
                TextField::new("profile-name", &self.display_name).outlined().label(tr("Display name")).w_full(),
            ))
            .child(MaterialButton::new("profile-save").variant(ButtonVariant::Tonal).child(tr("Save")).on_click(
                cx.listener(|this, _, window, cx| {
                    let name = this.display_name.read(cx).value().trim().to_owned();
                    this.act("Name changed", window, cx, move |a| {
                        Box::pin(async move {
                            a.set_display_name(Some(&name).filter(|n| !n.is_empty()).map(|s| s.as_str())).await
                        })
                    });
                }),
            ));
        let status = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().child(
                TextField::new("profile-status", &self.status_msg)
                    .outlined()
                    .label(tr("Status message"))
                    .placeholder(tr("What's happening?"))
                    .w_full(),
            ))
            .when(self.data.status_msg.is_some(), |d| {
                d.child(MaterialButton::new("profile-status-clear").variant(ButtonVariant::Text).child(tr("Clear")).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.status_msg.update(cx, |s, cx| s.set_value("", window, cx));
                        let online = Prefs::get(cx).share_presence;
                        this.act("Status cleared", window, cx, move |a| {
                            Box::pin(async move { a.set_status_message(None, online).await })
                        });
                    }),
                ))
            })
            .child(MaterialButton::new("profile-status-save").variant(ButtonVariant::Tonal).child(tr("Set")).on_click(
                cx.listener(|this, _, window, cx| {
                    let text = this.status_msg.read(cx).value().to_string();
                    let online = Prefs::get(cx).share_presence;
                    this.act("Status updated", window, cx, move |a| {
                        Box::pin(async move { a.set_status_message(Some(&text), online).await })
                    });
                }),
            ));
        let picture = Row::new("profile-avatar", "Change picture")
            .icon("image")
            .desc("Shown to everyone in every room")
            .chevron()
            .on_click(handler(cx, |_, window, cx| {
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
            }));
        page()
            .children(self.account_picker(cx))
            .child(group(
                Some("Profile"),
                vec![
                    card("profile-name-card", name.into_any_element()),
                    card("profile-status-card", status.into_any_element()),
                    picture,
                ],
            ))
            .children(self.account_controls(cx))
            .into_any_element()
    }

    /// Password and deactivation. Browser-signed-in accounts (MAS) do both on the account page.
    fn account_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if let Some(url) = self.data.manage_url.clone() {
            return vec![group(
                Some("Account"),
                vec![Row::new("profile-manage", "Open account page")
                    .icon("open_in_new")
                    .desc("Password, email, phone and closing your account")
                    .chevron()
                    .on_click(Rc::new(move |_, cx| cx.open_url(&url)))],
            )];
        }
        let password = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(TextField::new("pw-current", &self.password).outlined().label(tr("Current password")).w_full())
            .child(TextField::new("pw-new", &self.new_password).outlined().label(tr("New password")).w_full())
            .child(TextField::new("pw-new2", &self.new_password2).outlined().label(tr("New password again")).w_full())
            .child(div().flex().justify_end().child(
                MaterialButton::new("pw-change").variant(ButtonVariant::Filled).child(tr("Change password")).on_click(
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
            ));
        vec![
            group(Some("Password"), vec![card("pw-card", password.into_any_element())]),
            group(
                Some("Close account"),
                vec![
                    switch_row(
                        "deact-erase",
                        "Also erase my messages",
                        Some("Asks the server to hide what you sent from people who join later"),
                        self.erase,
                        handler(cx, |this, _, cx| {
                            this.erase = !this.erase;
                            cx.notify();
                        }),
                    ),
                    Row::new("deact", "Deactivate account")
                        .icon("person_remove")
                        .desc("For good: nobody can sign in to it again. Uses the current password above.")
                        .danger()
                        .on_click(handler(cx, |this, _, cx| {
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
                ],
            ),
        ]
    }

    /// Beeper connections: each network, its logins and their state; sign in, sign out, list.
    /// The bridge bot does the work and answers in its chat, which opens.
    fn connections_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut p = page().children(self.account_picker(cx));
        let Some(bridges) = &self.data.bridges else {
            return p
                .child(group(
                    None,
                    vec![card(
                        "conn-none",
                        desc_text("Connections are for Beeper accounts. Add one under Accounts, or pick it above, to manage its networks here.")
                            .into_any_element(),
                    )],
                ))
                .into_any_element();
        };
        let Some(account) = self.account else { return p.into_any_element() };
        let command = |cx: &mut Context<Self>, proto: String, cmd: String| {
            handler(cx, move |this, _, cx| this.bridge_command(account, proto.clone(), cmd.clone(), cx))
        };
        let state_text = |state: &str| -> &'static str {
            match state {
                "CONNECTED" | "RUNNING" => "Connected",
                "CONNECTING" => "Connecting",
                "BACKFILLING" => "Syncing history",
                "TRANSIENT_DISCONNECT" => "Reconnecting",
                "BAD_CREDENTIALS" => "Needs you to sign in again",
                "LOGGED_OUT" => "Signed out",
                _ => "Something's wrong",
            }
        };
        for (proto, name) in crate::create::NETWORKS {
            let Some(b) = bridges.iter().find(|b| b.protocol == proto) else { continue };
            let mut rows = Vec::new();
            for l in &b.logins {
                let ok = matches!(l.state.as_str(), "CONNECTED" | "RUNNING" | "BACKFILLING" | "CONNECTING");
                let desc = match &l.message {
                    Some(m) if !ok => format!("{} · {m}", tr(state_text(&l.state))),
                    _ => tr(state_text(&l.state)).to_string(),
                };
                let (proto2, id) = (proto.to_owned(), l.id.clone());
                rows.push(
                    Row::new(format!("conn-{proto}-{}", l.id), l.name.clone().unwrap_or_else(|| l.id.clone()))
                        .tint(
                            if ok { "check_circle" } else { "error" },
                            if ok { Tint::Green } else { Tint::Amber },
                        )
                        .desc(desc)
                        .trailing_text("Sign out")
                        .on_click(handler(cx, move |this, _, cx| {
                            let (proto, id) = (proto2.clone(), id.clone());
                            this.confirm = Some((
                                tr("Sign this login out of the network? Its chats stop syncing until you sign in again.")
                                    .to_string(),
                                Box::new(move |this, _, cx| {
                                    this.bridge_command(account, proto.clone(), format!("logout {id}"), cx)
                                }),
                            ));
                            cx.notify();
                        })),
                );
            }
            if b.logins.is_empty() {
                rows.push(
                    Row::new(format!("conn-{proto}-state"), tr(state_text(&b.state)))
                        .icon("info")
                        .desc(b.message.clone().unwrap_or_else(|| "No login on this network yet".to_owned()))
                        .plain(),
                );
            }
            rows.push(
                Row::new(
                    format!("conn-{proto}-add"),
                    if b.logins.is_empty() { "Sign in" } else { "Add another login" },
                )
                .icon("add_link")
                .chevron()
                .on_click(command(cx, proto.to_owned(), "login".into())),
            );
            rows.push(
                Row::new(format!("conn-{proto}-list"), "List logins")
                    .icon("list")
                    .desc("The bridge answers in its chat")
                    .chevron()
                    .on_click(command(cx, proto.to_owned(), "list-logins".into())),
            );
            p = p.child(group(Some(name), rows));
        }
        // Networks not connected yet.
        let rest: Vec<Seg> = crate::create::NETWORKS
            .iter()
            .filter(|(proto, _)| !bridges.iter().any(|b| b.protocol == *proto))
            .map(|(proto, name)| {
                Row::new(format!("conn-new-{proto}"), *name)
                    .icon("add_link")
                    .desc("Connect")
                    .chevron()
                    .on_click(command(cx, (*proto).to_owned(), "login".into()))
            })
            .collect();
        if !rest.is_empty() {
            p = p.child(group(Some("Connect a network"), rest));
        }
        p.into_any_element()
    }

    /// Send a command to a network's bridge bot, then open its chat.
    fn bridge_command(&mut self, account: AccountId, protocol: String, command: String, cx: &mut Context<Self>) {
        let mgr = self.mgr.clone();
        let task = on_backend(&self.rt, async move {
            let room = mgr.account(&account)?.bridge_command(&protocol, &command).await?;
            Ok::<_, accord_core::Error>(accord_core::RoomKey::new(account, room))
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Some(Ok(key)) => cx.emit(SettingsEvent::OpenRoom(key)),
                    Some(Err(e)) => this.notice = Some(format!("{}: {e}", tr("Couldn't reach the bridge"))),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// List the microphones and speakers (cpal can be slow, so off the UI thread).
    fn load_audio_devices(&mut self, cx: &mut Context<Self>) {
        let task = cx
            .background_executor()
            .spawn(async { (crate::audio::input_names(), crate::audio::output_names()) });
        cx.spawn(async move |this, cx| {
            let devices = task.await;
            let _ = this.update(cx, |this, cx| {
                this.audio_devices = Some(devices);
                cx.notify();
            });
        })
        .detach();
    }

    fn voice_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.audio_devices.is_none() {
            self.audio_devices = Some((Vec::new(), Vec::new()));
            self.load_audio_devices(cx);
        }
        let prefs = Prefs::get(cx).clone();
        let (inputs, outputs) = self.audio_devices.clone().unwrap_or_default();
        let device_list = |id: &'static str, names: Vec<String>, chosen: Option<String>, input: bool, cx: &mut Context<Self>| {
            let mut rows: Vec<Seg> = Vec::new();
            for (i, name) in std::iter::once(None).chain(names.into_iter().map(Some)).enumerate() {
                let selected = chosen == name;
                let label = name.clone().unwrap_or_else(|| tr("System default").to_string());
                let value = name.clone();
                rows.push(
                    Row::new(SharedString::from(format!("{id}-{i}")), label)
                        .icon(if selected { "radio_button_checked" } else { "radio_button_unchecked" })
                        .on_click(handler(cx, move |_, window, cx| {
                            let v = value.clone();
                            if input {
                                crate::audio::set_input_device(v.clone());
                                Prefs::update(window, cx, |p| p.audio_input = v);
                            } else {
                                cx.global_mut::<crate::audio::AudioOut>().set_output(v.clone());
                                Prefs::update(window, cx, |p| p.audio_output = v);
                            }
                            cx.notify();
                        })),
                );
            }
            rows
        };
        let mic_rows = device_list("mic", inputs, prefs.audio_input.clone(), true, cx);
        let out_rows = device_list("spk", outputs, prefs.audio_output.clone(), false, cx);
        // Microphone test: a live level meter.
        let testing = self.mic_test.is_some();
        let level = self.mic_test.as_ref().map(|r| r.level()).unwrap_or(0.);
        let meter = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(div().flex_1().child(
                LinearProgress::new("mic-level", tr("Microphone level")).value(Some(level.sqrt().clamp(0., 1.))),
            ))
            .child(
                MaterialButton::new("mic-test")
                    .variant(ButtonVariant::Tonal)
                    .icon(sym(if testing { "stop" } else { "mic" }))
                    .child(tr(if testing { "Stop" } else { "Test microphone" }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.mic_test.take().is_none() {
                            match crate::audio::Recorder::start() {
                                Ok(r) => {
                                    this.mic_test = Some(r);
                                    // Redraw the meter while testing.
                                    cx.spawn(async move |this, cx| loop {
                                        cx.background_executor().timer(std::time::Duration::from_millis(80)).await;
                                        let going = this
                                            .update(cx, |this, cx| {
                                                cx.notify();
                                                this.mic_test.is_some()
                                            })
                                            .unwrap_or(false);
                                        if !going {
                                            break;
                                        }
                                    })
                                    .detach();
                                }
                                Err(e) => this.notice = Some(format!("Couldn't open the microphone: {e}")),
                            }
                        }
                        cx.notify();
                    })),
            );
        let (ns, agc) = (prefs.noise_suppression, prefs.auto_gain);
        page()
            .child(group(Some("Microphone"), {
                let mut v = mic_rows;
                v.push(card("mic-meter", meter.into_any_element()));
                v
            }))
            .child(group(Some("Speaker"), out_rows))
            .child(group(
                Some("Voice messages"),
                vec![
                    switch_row(
                        "v-ns",
                        "Noise suppression",
                        Some("Soften background noise between words"),
                        ns,
                        handler(cx, move |_, window, cx| {
                            Prefs::update(window, cx, |p| p.noise_suppression = !ns);
                            cx.notify();
                        }),
                    ),
                    switch_row(
                        "v-agc",
                        "Automatic gain",
                        Some("Even out the volume of what you record"),
                        agc,
                        handler(cx, move |_, window, cx| {
                            Prefs::update(window, cx, |p| p.auto_gain = !agc);
                            cx.notify();
                        }),
                    ),
                    Row::new("v-aec", "Echo cancellation")
                        .icon("graphic_eq")
                        .desc("Always on in calls: Element Call cancels echo, noise and level itself")
                        .plain(),
                ],
            ))
            .child(
                div().flex().justify_end().px(px(16.)).child(
                    MaterialButton::new("audio-refresh")
                        .variant(ButtonVariant::Text)
                        .icon(sym("refresh"))
                        .child(tr("Refresh devices"))
                        .on_click(cx.listener(|this, _, _, cx| this.load_audio_devices(cx))),
                ),
            )
            .into_any_element()
    }

    /// App lock: PIN (hashed in the secret store), timeout and biometrics. App-wide.
    fn app_lock_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let prefs = Prefs::get(cx).clone();
        let has_pin = crate::applock::has_pin(self.mgr.config().secrets.as_ref());
        let on = prefs.app_lock && has_pin;
        let pin_card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().flex_1().child(
                        TextField::new("lock-pin", &self.lock_pin).outlined().label(tr("New PIN (4–12 digits)")).w_full(),
                    ))
                    .child(div().flex_1().child(
                        TextField::new("lock-pin2", &self.lock_pin2).outlined().label(tr("Repeat PIN")).w_full(),
                    )),
            )
            .child(div().flex().justify_end().child(
                MaterialButton::new("lock-set").variant(ButtonVariant::Tonal).child(tr(if on { "Change PIN" } else { "Turn on" })).on_click(
                    cx.listener(|this, _, window, cx| {
                        let pin = this.lock_pin.read(cx).value().trim().to_owned();
                        let again = this.lock_pin2.read(cx).value().trim().to_owned();
                        this.notice = Some(if !crate::applock::valid_pin(&pin) {
                            "A PIN is 4 to 12 digits".into()
                        } else if pin != again {
                            "The PINs don't match".into()
                        } else {
                            match crate::applock::set_pin(this.mgr.config().secrets.as_ref(), &pin) {
                                Ok(()) => {
                                    Prefs::update(window, cx, |p| p.app_lock = true);
                                    "App lock is on".into()
                                }
                                Err(e) => format!("Couldn't save the PIN: {e}"),
                            }
                        });
                        this.lock_pin.update(cx, |s, cx| s.set_value("", window, cx));
                        this.lock_pin2.update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    }),
                ),
            ));
        let mut segs: Vec<Seg> = Vec::new();
        if on {
            segs.push(switch_row(
                "lock-on",
                "Lock Accord",
                Some("Ask for your PIN when you come back to Accord"),
                true,
                handler(cx, |this, window, cx| {
                    let _ = crate::applock::clear_pin(this.mgr.config().secrets.as_ref());
                    Prefs::update(window, cx, |p| p.app_lock = false);
                    this.notice = Some("App lock is off".into());
                    cx.notify();
                }),
            ));
            let this = cx.entity().downgrade();
            let selected = crate::applock::TIMEOUTS
                .iter()
                .find(|(s, _)| *s == prefs.lock_timeout_secs)
                .map(|(s, _)| s.to_string())
                .unwrap_or_else(|| "60".into());
            let timeouts = ConnectedButtonGroup::new("lock-timeout", "Lock after")
                .options(crate::applock::TIMEOUTS.iter().map(|(s, l)| (SharedString::from(s.to_string()), tr(l))))
                .selected(SharedString::from(selected))
                .full_width()
                .on_change(move |v, window, cx| {
                    let secs = v.parse::<u64>().unwrap_or(60);
                    Prefs::update(window, cx, |p| p.lock_timeout_secs = secs);
                    let _ = this.update(cx, |_, cx| cx.notify());
                });
            segs.push(choice_card(
                "lock-timeout-card",
                "Lock after",
                "How long Accord can be in the background",
                timeouts.into_any_element(),
            ));
            if crate::os::biometrics_available() {
                let bio = prefs.lock_biometric;
                segs.push(switch_row(
                    "lock-bio",
                    "Unlock with biometrics",
                    Some("Fingerprint, face or your screen lock"),
                    bio,
                    handler(cx, move |_, window, cx| {
                        Prefs::update(window, cx, |p| p.lock_biometric = !bio);
                        cx.notify();
                    }),
                ));
            }
        }
        segs.push(card("lock-pin-card", pin_card.into_any_element()));
        group(Some("App lock"), segs)
    }

    fn security_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut p = page().child(self.app_lock_group(cx)).children(self.account_picker(cx));
        if let Some(s) = &self.data.status {
            let line = |id: &'static str, ok: bool, yes: &'static str, no: &'static str| {
                Row::new(id, if ok { yes } else { no })
                    .tint(if ok { "check_circle" } else { "error" }, if ok { Tint::Green } else { Tint::Amber })
                    .plain()
            };
            p = p.child(group(
                Some("Status"),
                vec![
                    line("st-device", s.device_verified, "This device is verified", "This device isn't verified yet"),
                    line("st-backup", s.backup_enabled, "Key backup is on", "Key backup is off"),
                    line(
                        "st-xsign",
                        s.cross_signing_complete,
                        "Cross-signing is set up",
                        "Cross-signing isn't complete",
                    ),
                ],
            ));
        }
        let id = self.account;
        let mut verification = vec![Row::new("sec-verify", "Verify with another device")
            .icon("devices")
            .desc("Compare emojis or scan a QR code")
            .chevron()
            .on_click(handler(cx, move |_, _, cx| {
                if let Some(id) = id {
                    cx.emit(SettingsEvent::Verify(id));
                }
            }))];
        if accord_core::CAN_SCAN_QR {
            verification.push(
                Row::new("sec-link", "Link new device")
                    .icon("qr_code_scanner")
                    .desc("Scan the QR code on a device you're signing in")
                    .chevron()
                    .on_click(handler(cx, move |_, _, cx| {
                        if let Some(id) = id {
                            cx.emit(SettingsEvent::LinkDevice(id));
                        }
                    })),
            );
        }
        p = p.child(group(Some("Verification"), verification));
        let unlock = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div().flex_1().child(
                    TextField::new("sec-recovery", &self.recovery)
                        .outlined()
                        .label(tr("Recovery key or passphrase"))
                        .w_full(),
                ),
            )
            .child(MaterialButton::new("sec-unlock").variant(ButtonVariant::Tonal).child(tr("Unlock")).on_click(
                cx.listener(|this, _, window, cx| {
                    let key = this.recovery.read(cx).value().trim().to_owned();
                    this.recovery.update(cx, |s, cx| s.set_value("", window, cx));
                    this.act("Unlocked: encrypted history will load", window, cx, move |a| {
                        Box::pin(async move { a.recover(&key).await })
                    });
                }),
            ));
        p = p.child(group(
            Some("Recovery"),
            vec![
                card("sec-unlock-card", unlock.into_any_element()),
                Row::new("sec-setup", "Set up recovery")
                    .icon("key")
                    .desc("Get a key that unlocks your encrypted history on new devices")
                    .chevron()
                    .on_click(handler(cx, |this, window, cx| this.make_key(false, window, cx))),
                Row::new("sec-reset", "Reset recovery key")
                    .icon("autorenew")
                    .desc("Make a new key; the old one stops working")
                    .chevron()
                    .on_click(handler(cx, |this, _, cx| {
                        this.confirm = Some((
                            "Make a new recovery key? The old one stops working.".into(),
                            Box::new(|this, window, cx| this.make_key(true, window, cx)),
                        ));
                        cx.notify();
                    })),
                Row::new("sec-reset-id", "Reset encryption")
                    .icon("restart_alt")
                    .desc("Only if you've lost every other device and your recovery key")
                    .danger()
                    .on_click(handler(cx, |this, _, cx| {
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
            ],
        ));
        p = p.child(group(
            Some("Room keys"),
            vec![
                card(
                    "sec-pass-card",
                    TextField::new("sec-pass", &self.passphrase)
                        .outlined()
                        .label(tr("Passphrase for the key file"))
                        .w_full()
                        .into_any_element(),
                ),
                Row::new("sec-export", "Export keys")
                    .icon("upload")
                    .desc("Save this device's room keys to a file")
                    .chevron()
                    .on_click(handler(cx, |this, window, cx| this.export_keys(window, cx))),
                Row::new("sec-import", "Import keys")
                    .icon("download")
                    .desc("Load room keys from a file")
                    .chevron()
                    .on_click(handler(cx, |this, window, cx| this.import_keys(window, cx))),
            ],
        ));

        // Sessions: enhanced manager with Inactive (>90d) filter, client type, IP/timestamp, and bulk sign-out.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let inactive_count = self.data.devices.iter().filter(|d| d.is_inactive(now_ms)).count();
        let selected_count = self.selected_sessions.len();
        let mut rows = Vec::new();
        if !self.data.devices.is_empty() {
            let inactive_only = self.sessions_inactive_only;
            let total_count = self.data.devices.len();
            rows.push(card(
                "sec-sessions-toolbar",
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        MaterialButton::new("sess-filter-all")
                            .variant(if !inactive_only { ButtonVariant::Filled } else { ButtonVariant::Outlined })
                            .child(format!("All ({total_count})"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sessions_inactive_only = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        MaterialButton::new("sess-filter-inactive")
                            .variant(if inactive_only { ButtonVariant::Filled } else { ButtonVariant::Outlined })
                            .child(format!("Inactive >90d ({inactive_count})"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sessions_inactive_only = true;
                                cx.notify();
                            })),
                    )
                    .when(inactive_count > 0, |d| {
                        d.child(
                            MaterialButton::new("sess-select-inactive")
                                .variant(ButtonVariant::Tonal)
                                .child(tr("Select inactive"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    for dev in &this.data.devices {
                                        if dev.is_inactive(now_ms) {
                                            this.selected_sessions.insert(dev.id.clone());
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .when(selected_count > 0, |d| {
                        d.child(
                            MaterialButton::new("sess-bulk-signout")
                                .variant(ButtonVariant::Filled)
                                .tone(ButtonTone::Danger)
                                .child(format!("Sign out selected ({selected_count})"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let ids: Vec<String> = this.selected_sessions.drain().collect();
                                    let pass = this.password.read(cx).value().to_string();
                                    let pass = (!pass.is_empty()).then_some(pass);
                                    this.act("Signed out selected sessions", window, cx, move |a| {
                                        Box::pin(async move { a.delete_devices(&ids, pass.as_deref()).await })
                                    });
                                })),
                        )
                    })
                    .into_any_element(),
            ));
        }
        for d in &self.data.devices {
            let inactive = d.is_inactive(now_ms);
            if self.sessions_inactive_only && !inactive {
                continue;
            }
            let (id1, id2, id3) = (d.id.clone(), d.id.clone(), d.id.clone());
            if self.renaming.as_deref() == Some(d.id.as_str()) {
                let field = div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().child(
                        TextField::new("rename-field", &self.rename).outlined().label(tr("Session name")).w_full(),
                    ))
                    .child(
                        MaterialButton::new("rename-save").variant(ButtonVariant::Tonal).child(tr("Save")).on_click(
                            cx.listener(move |this, _, window, cx| {
                                let (name, id) = (this.rename.read(cx).value().trim().to_owned(), id1.clone());
                                this.renaming = None;
                                this.act("Renamed", window, cx, move |a| {
                                    Box::pin(async move { a.rename_device(&id, &name).await })
                                });
                            }),
                        ),
                    );
                rows.push(card(SharedString::from(format!("rename-{}", d.id)), field.into_any_element()));
                continue;
            }
            let when = d
                .last_seen_ms
                .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
                .map(|t| t.with_timezone(&chrono::Local).format("%e %b %Y %H:%M").to_string())
                .unwrap_or_else(|| "Never seen".into());
            let name = d.name.clone().unwrap_or_else(|| d.id.clone());
            let selected = self.selected_sessions.contains(&d.id);
            let sub = [
                Some(d.client_kind().to_owned()),
                Some(d.id.clone()),
                d.last_seen_ip.clone(),
                Some(when),
                inactive.then(|| "Inactive >90d".to_owned()),
            ]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            let current = d.current;
            let name2 = name.clone();
            // The row opens a menu: select for bulk sign-out, rename, and sign out for other sessions.
            let this = cx.entity().downgrade();
            let (t1, t2, t3) = (this.clone(), this.clone(), this);
            let mut menu = MaterialMenu::new(SharedString::from(format!("dev-menu-{}", d.id))).width(220.).item(
                MaterialMenuItem::new(tr("Rename")).leading(icon("edit", 20., ON_VAR)).on_click(
                    move |_, window, cx| {
                        let (id, n) = (id1.clone(), name2.clone());
                        let _ = t1.update(cx, |this, cx| {
                            this.session_menu = None;
                            this.renaming = Some(id);
                            this.rename.update(cx, |s, cx| s.set_value(n, window, cx));
                            cx.notify();
                        });
                    },
                ),
            );
            if !current {
                menu = menu
                    .item(
                        MaterialMenuItem::new(if selected { tr("Deselect") } else { tr("Select for bulk sign-out") })
                            .leading(icon(if selected { "check_box" } else { "check_box_outline_blank" }, 20., ON_VAR))
                            .on_click(move |_, _, cx| {
                                let id = id3.clone();
                                let _ = t3.update(cx, |this, cx| {
                                    this.session_menu = None;
                                    if !this.selected_sessions.remove(&id) {
                                        this.selected_sessions.insert(id);
                                    }
                                    cx.notify();
                                });
                            }),
                    )
                    .item(MaterialMenuItem::new(tr("Sign out")).leading(icon("logout", 20., ON_VAR)).on_click(
                        move |_, window, cx| {
                            let id = id2.clone();
                            let _ = t2.update(cx, |this, cx| {
                                this.session_menu = None;
                                this.sign_out_device(id, window, cx);
                            });
                        },
                    ));
            }
            let title = if current {
                format!("{name} (this one)")
            } else if selected {
                format!("✓ {name}")
            } else {
                name
            };
            let item = Row::new(format!("dev-{}", d.id), title)
                .icon(d.client_icon())
                .desc(sub)
                .icon_trailing_more()
                .item();
            let (dev, open) = (d.id.clone(), self.session_menu.as_deref() == Some(d.id.as_str()));
            let on_open = cx.listener(move |this, open: &bool, _, cx| {
                this.session_menu = open.then(|| dev.clone());
                cx.notify();
            });
            let popup_id = SharedString::from(format!("dev-popup-{}", d.id));
            rows.push(Box::new(move |corners| {
                MenuPopup::new(popup_id, item.segment(corners), menu)
                    .anchor(gpui::Anchor::TopRight)
                    .open(open)
                    .on_open_change(on_open)
                    .into_any_element()
            }));
        }
        if self.data.manage_url.is_none() {
            rows.push(card(
                "sec-password-card",
                TextField::new("sec-password", &self.password)
                    .outlined()
                    .label(tr("Password (to sign out sessions or reset encryption)"))
                    .w_full()
                    .into_any_element(),
            ));
        }
        if !rows.is_empty() {
            p = p.child(group(Some("Sessions"), rows));
        }

        // Invite rules & moderation policy lists (Mjolnir / Draupnir).
        let ignore_unknown = self.data.ignore_unknown_invites;
        let this_inv = cx.entity().downgrade();
        let mut mod_rows = vec![Row::new("sec-ignore-unknown", tr("Ignore invites from unknown people"))
            .icon("person_off")
            .desc(tr("Automatically filter room invites from users you don't share a room with"))
            .switch(ignore_unknown)
            .on_click(std::rc::Rc::new(move |window, cx| {
                let next = !ignore_unknown;
                let _ = this_inv.update(cx, |this, cx| {
                    this.data.ignore_unknown_invites = next;
                    this.act("Invite rule updated", window, cx, move |a| {
                        Box::pin(async move { a.set_ignore_unknown_invites(next).await })
                    });
                });
            }))];
        for list in &self.data.policy_lists {
            let rid = list.room_id.clone();
            let this_pol = cx.entity().downgrade();
            let desc = if list.rule_count > 0 {
                format!("{} · {} rules", list.room_id, list.rule_count)
            } else {
                list.room_id.clone()
            };
            mod_rows.push(
                Row::new(format!("pol-{rid}"), list.name.clone())
                    .icon("gavel")
                    .desc(desc)
                    .trailing_text(tr("Unsubscribe"))
                    .on_click(std::rc::Rc::new(move |window, cx| {
                        let rid = rid.clone();
                        let _ = this_pol.update(cx, |this, cx| {
                            this.act("Unsubscribed from policy list", window, cx, move |a| {
                                Box::pin(async move { a.unsubscribe_policy_list(&rid).await })
                            });
                        });
                    })),
            );
        }
        mod_rows.push(card(
            "sec-policy-add",
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div().flex_1().child(
                        TextField::new("policy-list-input", &self.policy_list_input)
                            .outlined()
                            .label(tr("Subscribe to Mjolnir / Draupnir policy list"))
                            .w_full(),
                    ),
                )
                .child(
                    MaterialButton::new("policy-list-sub")
                        .variant(ButtonVariant::Filled)
                        .child(tr("Subscribe"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let val = this.policy_list_input.read(cx).value().trim().to_owned();
                            if val.is_empty() {
                                return;
                            }
                            this.policy_list_input.update(cx, |s, cx| s.set_value("", window, cx));
                            this.act("Subscribed to policy list", window, cx, move |a| {
                                Box::pin(async move {
                                    a.subscribe_policy_list(&val).await?;
                                    Ok(())
                                })
                            });
                        })),
                )
                .into_any_element(),
        ));
        p = p.child(group(Some("Invite rules & moderation"), mod_rows));

        p.into_any_element()
    }

    fn notifications_section(&self, cx: &mut Context<Self>) -> AnyElement {
        use accord_core::{PushRuleToggle, RoomNotificationMode as Mode};
        let dnd = self.mgr.notifications().do_not_disturb();
        let sounds = Prefs::get(cx).notification_sounds;
        let this = cx.entity().downgrade();
        let mode_group = |id: &'static str, encrypted: bool, one_to_one: bool, current: Mode| {
            let this = this.clone();
            ConnectedButtonGroup::new(id, "Default")
                .options([("all", tr("All messages")), ("mentions", tr("Mentions")), ("mute", tr("Off"))])
                .selected(match current {
                    Mode::MentionsAndKeywordsOnly => "mentions",
                    Mode::Mute => "mute",
                    Mode::AllMessages => "all",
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
                            Box::pin(async move { a.set_room_push_default(encrypted, one_to_one, m).await })
                        });
                    });
                })
                .into_any_element()
        };
        let rule_switch = |id: &'static str,
                           title: &'static str,
                           desc: &'static str,
                           on: bool,
                           toggle: PushRuleToggle| {
            let this = this.clone();
            switch_row(
                id,
                title,
                Some(desc),
                on,
                Rc::new(move |window, cx| {
                    let next = !on;
                    let _ = this.update(cx, |this, cx| {
                        this.act("Push rule updated", window, cx, move |a| {
                            Box::pin(async move { a.set_push_rule_toggle(toggle, next).await })
                        });
                    });
                }),
            )
        };
        let mut chips = div().flex().flex_wrap().gap(px(8.));
        for k in &self.data.keywords {
            let k2 = k.clone();
            chips = chips.child(InputChip::new(SharedString::from(format!("kw-{k}")), k.clone()).on_click(
                cx.listener(move |this, _, window, cx| {
                    let k = k2.clone();
                    this.act("Keyword removed", window, cx, move |a| {
                        Box::pin(async move { a.remove_keyword(&k).await })
                    });
                }),
            ));
        }
        let add = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .child(TextField::new("n-keyword", &self.keyword).outlined().label(tr("Add a keyword")).w_full()),
            )
            .child(MaterialButton::new("n-keyword-add").variant(ButtonVariant::Tonal).child(tr("Add")).on_click(
                cx.listener(|this, _, window, cx| {
                    let k = this.keyword.read(cx).value().trim().to_owned();
                    if k.is_empty() {
                        return;
                    }
                    this.keyword.update(cx, |s, cx| s.set_value("", window, cx));
                    this.act("Keyword added", window, cx, move |a| Box::pin(async move { a.add_keyword(&k).await }));
                }),
            ));
        let keywords = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(title_text("Keywords"))
            .child(desc_text("You're notified when these words are mentioned, in any room. Click one to remove it."))
            .when(!self.data.keywords.is_empty(), |d| d.child(chips))
            .child(add);
        // Android: whether pushes reach Accord while it is closed (UnifiedPush).
        let push = crate::os::push_distributor().map(|d| {
            let (title, desc) = if d.is_empty() {
                (
                    "Background notifications are off",
                    "Install a UnifiedPush distributor, such as ntfy, to be notified while Accord is closed".to_owned(),
                )
            } else {
                ("Background notifications", format!("Delivered by {d} (UnifiedPush) while Accord is closed"))
            };
            Row::new("n-push", title).icon("cloud_sync").desc(desc).plain()
        });
        page()
            .children(push.map(|row| group(Some("Push"), vec![row])))
            .child(group(
                Some("General"),
                vec![
                    switch_row(
                        "n-dnd",
                        "Do not disturb",
                        Some("No desktop notifications from any account"),
                        dnd,
                        handler(cx, |this, _, cx| {
                            let n = this.mgr.notifications();
                            n.set_do_not_disturb(!n.do_not_disturb());
                            cx.notify();
                        }),
                    ),
                    switch_row(
                        "n-sounds",
                        "Notification sounds",
                        Some("Play a sound with each notification"),
                        sounds,
                        Rc::new(|window, cx| {
                            Prefs::update(window, cx, |p| p.notification_sounds = !p.notification_sounds)
                        }),
                    ),
                ],
            ))
            .children(self.account_picker(cx))
            .child(group(
                Some("Defaults"),
                vec![
                    choice_card(
                        "n-dm-card",
                        "Direct messages (unencrypted)",
                        "What notifies you in unencrypted one-to-one chats",
                        mode_group("n-dm", false, true, self.data.push_rules.dm_unencrypted),
                    ),
                    choice_card(
                        "n-dm-enc-card",
                        "Direct messages (encrypted)",
                        "What notifies you in encrypted one-to-one chats",
                        mode_group("n-dm-enc", true, true, self.data.push_rules.dm_encrypted),
                    ),
                    choice_card(
                        "n-group-card",
                        "Group rooms (unencrypted)",
                        "What notifies you in unencrypted group rooms",
                        mode_group("n-group", false, false, self.data.push_rules.group_unencrypted),
                    ),
                    choice_card(
                        "n-group-enc-card",
                        "Group rooms (encrypted)",
                        "What notifies you in encrypted group rooms",
                        mode_group("n-group-enc", true, false, self.data.push_rules.group_encrypted),
                    ),
                ],
            ))
            .child(group(
                Some("Push rules"),
                vec![
                    rule_switch(
                        "n-rule-room",
                        "@room notifications",
                        "Notify when someone mentions the entire room",
                        self.data.push_rules.room_mentions,
                        PushRuleToggle::RoomMentions,
                    ),
                    rule_switch(
                        "n-rule-invite",
                        "Room invitations",
                        "Notify when you're invited to a new room",
                        self.data.push_rules.invites,
                        PushRuleToggle::Invites,
                    ),
                    rule_switch(
                        "n-rule-call",
                        "Incoming calls",
                        "Notify on voice and video calls",
                        self.data.push_rules.calls,
                        PushRuleToggle::Calls,
                    ),
                    rule_switch(
                        "n-rule-tombstone",
                        "Room upgrades",
                        "Notify when a room is upgraded to a new version",
                        self.data.push_rules.room_upgrades,
                        PushRuleToggle::RoomUpgrades,
                    ),
                    rule_switch(
                        "n-rule-bots",
                        "Mute bot & notice messages",
                        "Suppress notifications for m.notice messages from bots",
                        self.data.push_rules.suppress_bots,
                        PushRuleToggle::SuppressBots,
                    ),
                ],
            ))
            .child(group(Some("Mentions"), vec![card("n-keywords-card", keywords.into_any_element())]))
            .into_any_element()
    }

    fn appearance_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = Prefs::get(cx).clone();
        let theme = ConnectedButtonGroup::new("a-theme", "Theme")
            .options([("dark", tr("Dark")), ("light", tr("Light")), ("system", tr("System"))])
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
            });
        let accents = div().flex().flex_wrap().gap(px(10.)).children(ACCENTS.iter().map(|(seed, name)| {
            let seed = *seed;
            let current = p.accent == seed;
            MaterialTooltip::plain(SharedString::from(format!("accent-tip-{seed:06x}")), *name).trigger(
                div()
                    .id(SharedString::from(format!("accent-{seed:06x}")))
                    .accessible(gpui::Role::Button, *name)
                    .size(px(36.))
                    .rounded_full()
                    .bg(hex(seed))
                    .cursor_pointer()
                    .when(current, |d| d.border_2().border_color(c(ON)))
                    .on_click(move |_, window, cx| Prefs::update(window, cx, |p| p.accent = seed)),
            )
        }));
        let size = ConnectedButtonGroup::new("a-size", "Text size")
            .options([("0.9", tr("Smaller")), ("1", tr("Default")), ("1.1", tr("Larger")), ("1.25", tr("Largest"))])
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
            });
        let layout = ConnectedButtonGroup::new("a-layout", "Message layout")
            .options([("bubbles", tr("Bubbles")), ("compact", tr("Compact"))])
            .selected(if p.layout == Layout::Bubbles { "bubbles" } else { "compact" })
            .full_width()
            .on_change(|v, window, cx| {
                let l = if v.as_ref() == "compact" { Layout::Compact } else { Layout::Bubbles };
                Prefs::update(window, cx, |p| p.layout = l);
            });
        let mut langs: Vec<(String, SharedString)> = vec![("system".into(), tr("System"))];
        langs.extend(crate::i18n::LANGUAGES.iter().map(|(code, name)| ((*code).to_owned(), SharedString::from(*name))));
        let language = ConnectedButtonGroup::new("a-language", "Language")
            .options(langs)
            .selected(p.language.clone())
            .full_width()
            .on_change(|v, window, cx| {
                let v = v.to_string();
                Prefs::update(window, cx, move |p| p.language = v);
            });
        page()
            .child(group(
                Some("Language"),
                vec![choice_card(
                    "a-language-card",
                    "Language",
                    "Accord's own text; untranslated text stays in English",
                    language.into_any_element(),
                )],
            ))
            .child(group(
                Some("Theme"),
                [choice_card("a-theme-card", "Theme", "Dark, light, or follow the system", theme.into_any_element())]
                    .into_iter()
                    .chain(crate::os::system_palette().is_some().then(|| {
                        switch_row(
                            "a-system-colors",
                            "Use system colours",
                            Some("Material You: colours from your wallpaper"),
                            p.system_colors,
                            Rc::new(|window, cx| Prefs::update(window, cx, |p| p.system_colors = !p.system_colors)),
                        )
                    }))
                    .chain((!(p.system_colors && crate::os::system_palette().is_some())).then(|| {
                        choice_card(
                            "a-accent-card",
                            "Accent colour",
                            "The colour every other colour is made from",
                            accents.into_any_element(),
                        )
                    }))
                    .collect(),
            ))
            .child(group(
                Some("Display"),
                vec![
                    choice_card(
                        "a-size-card",
                        "Text size",
                        "For messages and the rest of Accord",
                        size.into_any_element(),
                    ),
                    choice_card(
                        "a-layout-card",
                        "Message layout",
                        "Bubbles, or everything on the left",
                        layout.into_any_element(),
                    ),
                ],
            ))
            .into_any_element()
    }

    fn application_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = Prefs::get(cx).close_to_tray;
        page()
            .child(group(
                Some("Window"),
                vec![switch_row(
                    "app-close-to-tray",
                    "Close to tray",
                    Some("Closing the window keeps Accord running in the tray; quit from the tray icon"),
                    on,
                    Rc::new(move |window, cx| Prefs::update(window, cx, |p| p.close_to_tray = !on)),
                )],
            ))
            .into_any_element()
    }

    fn chat_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = Prefs::get(cx).clone();
        let toggle = |id: &'static str, title: &'static str, sub: &'static str, on: bool, f: fn(&mut Prefs)| {
            switch_row(id, title, Some(sub), on, Rc::new(move |window, cx| Prefs::update(window, cx, f)))
        };
        let on = p.share_presence;
        let presence = switch_row(
            "c-presence",
            "Share online status",
            Some("Show people when you're online, on servers that support it"),
            on,
            handler(cx, move |this, window, cx| {
                Prefs::update(window, cx, |p| p.share_presence = !on);
                let mgr = this.mgr.clone();
                this.rt.spawn(async move {
                    for a in mgr.accounts() {
                        let _ = a.set_presence(!on).await;
                    }
                });
            }),
        );
        let mut ignored: Vec<Seg> = Vec::new();
        for u in &self.data.ignored {
            let u2 = u.clone();
            ignored.push(
                Row::new(format!("ign-{u}"), u.clone()).icon("person_off").trailing_text("Stop ignoring").on_click(
                    handler(cx, move |this, window, cx| {
                        let u = u2.clone();
                        this.act("No longer ignored", window, cx, move |a| {
                            Box::pin(async move { a.unignore_user(&u).await })
                        });
                    }),
                ),
            );
        }
        if ignored.is_empty() {
            ignored.push(card("ign-none", desc_text("You aren't ignoring anyone.").into_any_element()));
        }
        page()
            .child(group(
                Some("Messages"),
                vec![
                    toggle(
                        "c-previews",
                        "Link previews",
                        "Show a card for web links in messages",
                        p.url_previews,
                        |p| p.url_previews = !p.url_previews,
                    ),
                    toggle(
                        "c-images",
                        "Load images automatically",
                        "Otherwise, click an image to load it",
                        p.autoload_images,
                        |p| p.autoload_images = !p.autoload_images,
                    ),
                ],
            ))
            .child(group(
                Some("Privacy"),
                vec![
                    toggle("c-receipts", "Show read receipts", "Who has read up to a message", p.show_receipts, |p| {
                        p.show_receipts = !p.show_receipts
                    }),
                    toggle(
                        "c-private",
                        "Private read receipts",
                        "Others don't see what you've read",
                        p.private_receipts,
                        |p| p.private_receipts = !p.private_receipts,
                    ),
                    toggle(
                        "c-typing",
                        "Send typing notifications",
                        "Let others see when you're typing",
                        p.send_typing,
                        |p| p.send_typing = !p.send_typing,
                    ),
                    presence,
                ],
            ))
            .children(self.account_picker(cx))
            .child(group(Some("Ignored people"), ignored))
            .into_any_element()
    }

    fn shortcuts_section(&self, cx: &mut Context<Self>) -> AnyElement {
        const KEYS: [(&str, &str); 19] = [
            ("Ctrl+K", "Jump to a conversation (any account)"),
            ("Alt+Shift+Down", "Next unread conversation"),
            ("Alt+Shift+Up", "Previous unread conversation"),
            ("Shift+Escape", "Mark current conversation as read"),
            ("Ctrl+F", "Search messages in current conversation"),
            ("Ctrl+,", "Open Settings"),
            ("Ctrl+Shift+M", "Toggle Do Not Disturb"),
            ("Double-click / Double-tap", "Edit your own message, or reply to another"),
            ("Enter", "Send"),
            ("Shift+Enter", "New line"),
            ("Ctrl+B / Ctrl+I", "Bold / italic"),
            ("Up", "Edit your last message (empty composer)"),
            ("Escape", "Cancel reply or edit; close popups"),
            ("Tab", "Accept an autocomplete suggestion"),
            ("Ctrl+V", "Paste an image to send it"),
            ("@ / # / :", "Autocomplete people, rooms and emoji"),
            ("/", "Slash commands (type /help)"),
            ("Right-click", "Room and message menus"),
            ("Ctrl+click", "Open a link without asking"),
        ];
        let q = self.shortcuts_search.read(cx).value().trim().to_ascii_lowercase();
        let mut rows: Vec<Seg> = vec![card(
            "shortcuts-filter-card",
            TextField::new("shortcuts-filter", &self.shortcuts_search)
                .outlined()
                .label(tr("Search keyboard shortcuts"))
                .w_full()
                .into_any_element(),
        )];
        for (i, (k, what)) in KEYS.iter().enumerate() {
            if !q.is_empty() && !k.to_ascii_lowercase().contains(&q) && !what.to_ascii_lowercase().contains(&q) {
                continue;
            }
            rows.push(Row::new(format!("key-{i}"), *what).icon("keyboard").trailing_text(*k).plain());
        }
        page().child(group(Some("Keyboard shortcuts"), rows)).into_any_element()
    }

    fn about_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let data = self.mgr.config().paths.data.clone();
        let logs = self.mgr.config().paths.log_dir();
        let version = env!("CARGO_PKG_VERSION");
        // Header: the mark, the name, the version and where it lives.
        let header = div()
            .id("about-header")
            .p(px(24.))
            .bg(c(ColorRole::SURFACE_CONTAINER))
            .flex()
            .items_center()
            .gap(px(24.))
            .child(gpui::img(crate::app::logo_image()).size(px(96.)).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        typo(div().text_color(c(ON)), TypeRole::HeadlineMedium)
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(tr("Accord")),
                    )
                    .child(typo(div().text_color(c(PRIMARY)), TypeRole::LabelLarge).child(format!("Version {version}")))
                    .child(desc_text(
                        "A Material 3 Matrix client for several accounts at once, with Beeper bridges built in.",
                    ))
                    .child(
                        div()
                            .pt(px(8.))
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(
                                MaterialButton::new("about-source")
                                    .variant(ButtonVariant::Tonal)
                                    .icon(sym("code"))
                                    .child(tr("Source code"))
                                    .on_click(|_, _, cx| cx.open_url("https://github.com/dim-ghub/Accord")),
                            )
                            .child(
                                MaterialButton::new("about-licence")
                                    .variant(ButtonVariant::Outlined)
                                    .icon(sym("gavel"))
                                    .child(tr("GPL-3.0 licence"))
                                    .on_click(|_, _, cx| {
                                        cx.open_url("https://github.com/dim-ghub/Accord/blob/main/LICENSE")
                                    }),
                            ),
                    ),
            );
        let storage = self
            .storage
            .clone()
            .unwrap_or_else(|| StorageBreakdown::measure(&self.mgr.config().paths));
        let dnd = self.mgr.notifications().do_not_disturb();
        let sounds = Prefs::get(cx).notification_sounds;
        let online = crate::os::network_online();
        let active_accounts = self
            .accounts
            .iter()
            .filter(|a| matches!(a.state, accord_core::AccountState::Syncing))
            .count();
        let total_accounts = self.accounts.len();
        let push_info = crate::os::push_distributor();
        let diag_rows: Vec<Seg> = vec![
            Row::new("diag-dnd", "Do not disturb")
                .icon(if dnd { "notifications_off" } else { "notifications_active" })
                .desc(if dnd {
                    "Currently ON — all desktop notifications are suppressed"
                } else {
                    "Off — notifications are allowed"
                })
                .trailing_text(if dnd { "Muted" } else { "OK" })
                .plain(),
            Row::new("diag-net", "Network & sync")
                .icon(if online && active_accounts > 0 { "cloud_done" } else { "cloud_off" })
                .desc(format!(
                    "{} · {active_accounts}/{total_accounts} account(s) syncing · sounds {}",
                    if online { "Online" } else { "Offline" },
                    if sounds { "on" } else { "off" }
                ))
                .trailing_text(if online && active_accounts == total_accounts && total_accounts > 0 {
                    "OK"
                } else {
                    "Check"
                })
                .plain(),
            Row::new("diag-push", "Push delivery")
                .icon("cloud_sync")
                .desc(match &push_info {
                    Some(d) if !d.is_empty() => format!("UnifiedPush distributor: {d}"),
                    Some(_) => "No UnifiedPush distributor registered (background push off)".into(),
                    None => "Desktop foreground/tray sync active".into(),
                })
                .trailing_text(match &push_info {
                    Some(d) if d.is_empty() => "Off",
                    _ => "OK",
                })
                .plain(),
        ];

        let storage_rows: Vec<Seg> = vec![
            Row::new("stor-media", "Media cache")
                .icon("photo_library")
                .desc("Downloaded images, thumbnails and attachments (re-downloaded on demand)")
                .trailing_text(fmt_bytes(storage.media_bytes))
                .on_click(handler(cx, |this, _, cx| {
                    let removed = clear_media_cache(&this.mgr.config().paths);
                    this.storage = Some(StorageBreakdown::measure(&this.mgr.config().paths));
                    this.notice = Some(if removed > 0 {
                        "Media cache cleared".into()
                    } else {
                        "Media cache is already empty".into()
                    });
                    cx.notify();
                })),
            Row::new("stor-db", "Crypto & SQLite store")
                .icon("storage")
                .desc("Encrypted room keys, sync state and message databases")
                .trailing_text(fmt_bytes(storage.store_bytes))
                .plain(),
            Row::new("stor-temp", "Temp files & logs")
                .icon("cleaning_services")
                .desc("Temporary uploads, share staging and diagnostic logs (click to clear)")
                .trailing_text(fmt_bytes(storage.temp_bytes))
                .on_click(handler(cx, |this, _, cx| {
                    let removed = clear_temp_and_logs(&this.mgr.config().paths);
                    this.storage = Some(StorageBreakdown::measure(&this.mgr.config().paths));
                    this.notice = Some(if removed > 0 {
                        "Temp files & logs cleared".into()
                    } else {
                        "Nothing to clear".into()
                    });
                    cx.notify();
                })),
            Row::new("stor-refresh", "Refresh storage usage")
                .icon("refresh")
                .desc(format!("Total Accord disk usage: {}", fmt_bytes(storage.total_bytes())))
                .on_click(handler(cx, |this, _, cx| {
                    this.storage = Some(StorageBreakdown::measure(&this.mgr.config().paths));
                    this.notice = Some("Storage usage refreshed".into());
                    cx.notify();
                })),
        ];

        page()
            .child(group(None, vec![Box::new(move |corners| shape(header, corners).into_any_element())]))
            .child(group(Some("Storage & cache"), storage_rows))
            .child(group(Some("Notification troubleshooter"), diag_rows))
            .child(group(
                Some("Help & diagnostics"),
                vec![
                    Row::new("about-export-logs", "Export redacted debug logs")
                        .icon("file_download")
                        .desc("Saves diagnostics with tokens, passwords and keys stripped")
                        .chevron()
                        .on_click(handler(cx, |this, _, cx| {
                            let paths = &this.mgr.config().paths;
                            match export_redacted_logs(paths, this.accounts.len(), this.mgr.notifications().do_not_disturb()) {
                                Ok(out_path) => {
                                    this.storage = Some(StorageBreakdown::measure(paths));
                                    this.notice = Some(format!("Exported redacted log to {}", out_path.display()));
                                    if let Some(parent) = out_path.parent() {
                                        crate::os::open_path(parent);
                                    }
                                }
                                Err(e) => {
                                    this.notice = Some(format!("Couldn't export logs: {e}"));
                                }
                            }
                            cx.notify();
                        })),
                    Row::new("about-bug", "Report a bug")
                        .icon("bug_report")
                        .desc("Opens a new issue on GitHub")
                        .chevron()
                        .on_click(Rc::new(|_, cx| cx.open_url("https://github.com/dim-ghub/Accord/issues/new"))),
                    Row::new("about-logs", "Open logs folder")
                        .icon("description")
                        .desc("Raw local log directory")
                        .chevron()
                        .on_click(Rc::new(move |_, _| {
                            let _ = std::fs::create_dir_all(&logs);
                            crate::os::open_path(&logs);
                        })),
                    Row::new("about-data", "Open data folder")
                        .icon("folder_open")
                        .desc("Accounts, preferences and the message cache")
                        .chevron()
                        .on_click(Rc::new(move |_, _| {
                            crate::os::open_path(&data);
                        })),
                ],
            ))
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

    // ---- navigation --------------------------------------------------------------------------

    fn render_nav(&self, compact: bool, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let q = self.search.read(cx).value().trim().to_lowercase();
        let matches = |e: &NavEntry| q.is_empty() || [e.2, e.3, e.4].iter().any(|t| t.to_lowercase().contains(&q));
        let mut list =
            div().id("settings-nav").size_full().overflow_y_scroll().track_scroll(&self.nav_scroll).flex().flex_col();
        let mut any = false;
        for (title, entries) in NAV {
            // The tray is a desktop thing.
            let shown: Vec<&NavEntry> = entries
                .iter()
                .filter(|e| matches(e) && !(cfg!(target_os = "android") && e.0 == Section::Application))
                .collect();
            if shown.is_empty() {
                continue;
            }
            any = true;
            list = list.child(
                typo(div().pl(px(16.)).pt(px(16.)).pb(px(8.)).text_color(c(PRIMARY)), TypeRole::LabelLarge)
                    .child(tr(title)),
            );
            let n = shown.len();
            let mut col = div().flex().flex_col().gap(px(2.));
            for (i, &&(s, ic, name, sub, _)) in shown.iter().enumerate() {
                let selected = !compact && s == self.section;
                col = col.child(nav_item(
                    SharedString::from(format!("nav-{name}")),
                    ic,
                    name,
                    sub,
                    selected,
                    false,
                    list_corners(i, n),
                    cx.listener(move |this, _, _, cx| {
                        this.section = s;
                        this.notice = None;
                        if compact {
                            this.mobile_detail = true;
                            this.detail_anim = Some((true, std::time::Instant::now()));
                        }
                        cx.notify();
                    }),
                ));
            }
            list = list.child(col);
        }
        if !any {
            list = list.child(desc_text("No settings match.").pl(px(16.)).pt(px(16.)));
        }
        // A trailing spacer: padding on a scrolling column isn't scrollable.
        let list = list.child(div().h(px(24.)).flex_none());
        div()
            .when(!compact, |d| d.w(px(340.)).flex_none().h_full().px(px(20.)).pt(px(16.)))
            .when(compact, |d| d.flex_1().w_full().min_h(px(0.)).px(px(16.)).pt(px(4.)))
            .flex()
            .flex_col()
            .child(SearchField::new(&self.search).leading(icon("search", 24., ON_VAR)).when(!q.is_empty(), |f| {
                f.trailing(IconButton::new("settings-search-clear", sym("close"), "Clear").on_click(cx.listener(
                    |this, _, window, cx| {
                        this.search.update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    },
                )))
            }))
            .child(div().h(px(8.)))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .relative()
                    .child(list)
                    .children(edge_fades(BG, scroll_overflow(&self.nav_scroll))),
            )
            .into_any_element()
    }
}

// ---- building blocks (Lampcord-style connected cards) ----------------------------------------

/// (section, icon, title, one-line description, extra search words)
type NavEntry = (Section, &'static str, &'static str, &'static str, &'static str);

const NAV: [(&str, &[NavEntry]); 3] = [
    (
        "Your accounts",
        &[
            (
                Section::Accounts,
                "group",
                "Accounts",
                "Add, order, pause and remove accounts",
                "sign in sign out beeper matrix rename colour pause remove verify",
            ),
            (
                Section::Profile,
                "person",
                "Profile",
                "Your name, picture and password",
                "display name avatar picture password deactivate close account",
            ),
            (
                Section::Connections,
                "hub",
                "Connections",
                "Networks connected through Beeper",
                "bridges whatsapp telegram signal discord instagram login logout networks",
            ),
            (
                Section::Security,
                "shield_lock",
                "Encryption & sessions",
                "Verification, recovery and devices",
                "verify recovery key backup sessions devices export import reset encryption",
            ),
        ],
    ),
    (
        "App",
        &[
            (
                Section::Notifications,
                "notifications",
                "Notifications",
                "Control how you're notified",
                "sounds do not disturb keywords mentions",
            ),
            (
                Section::Voice,
                "mic",
                "Voice & video",
                "Microphone, speaker and voice messages",
                "microphone speaker headphones audio device level noise gain echo",
            ),
            (
                Section::Appearance,
                "palette",
                "Appearance",
                "Theme, colour, text size and layout",
                "dark light accent bubbles compact language translation",
            ),
            (
                Section::Chat,
                "forum",
                "Chat",
                "Previews, receipts and privacy",
                "link images typing ignored online presence",
            ),
            (Section::Shortcuts, "keyboard", "Keyboard shortcuts", "Every key Accord knows", "keys hotkeys"),
            (
                Section::Application,
                "desktop_windows",
                "Application",
                "Closing the window and the tray",
                "tray close minimise minimize background",
            ),
        ],
    ),
    (
        "About",
        &[(
            Section::About,
            "info",
            "About",
            "Version, licence and help",
            "version licence source logs bug report data folder cache images",
        )],
    ),
];

fn section_title(s: Section) -> &'static str {
    NAV.iter().flat_map(|(_, e)| e.iter()).find(|e| e.0 == s).map(|e| e.2).unwrap_or_default()
}

type Handler = Rc<dyn Fn(&mut Window, &mut gpui::App)>;

/// A click handler that runs on the settings view.
fn handler(
    cx: &mut Context<SettingsView>,
    f: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Handler {
    let l = cx.listener(move |this, _: &(), window, cx| f(this, window, cx));
    Rc::new(move |window, cx| l(&(), window, cx))
}

/// One piece of a group, built once the group knows its corners (the kit's connected
/// segments: outer corners round, inner ones tight).
type Seg = Box<dyn FnOnce(OuterCorners) -> AnyElement>;

/// The same corners as the kit's list segments, for cards of fields and choices.
fn shape<E: Styled>(el: E, corners: OuterCorners) -> E {
    let r = |o: bool| px(if o { 16. } else { 4. });
    el.rounded_tl(r(corners[0])).rounded_tr(r(corners[1])).rounded_br(r(corners[2])).rounded_bl(r(corners[3]))
}

/// A page: its groups, 16 apart.
fn page() -> gpui::Div {
    div().w_full().py(px(16.)).flex().flex_col().gap(px(16.))
}

/// A titled group of connected list items and cards.
fn group(title: Option<&str>, segs: Vec<Seg>) -> AnyElement {
    let n = segs.len();
    div()
        .px(px(16.))
        .flex()
        .flex_col()
        .children(title.map(|t| {
            typo(div().pl(px(16.)).pt(px(8.)).pb(px(12.)).text_color(c(PRIMARY)), TypeRole::TitleSmall)
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(tr(t))
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(segs.into_iter().enumerate().map(|(i, f)| f(list_corners(i, n)))),
        )
        .into_any_element()
}

fn title_text(t: impl Into<SharedString>) -> gpui::Div {
    let t: SharedString = t.into();
    typo(div().text_color(c(ON)), TypeRole::TitleMedium).child(tr(&t))
}

fn desc_text(t: impl Into<SharedString>) -> gpui::Div {
    let t: SharedString = t.into();
    typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(tr(&t))
}

/// A card of free content (fields, buttons) in a group.
fn card(id: impl Into<SharedString>, content: AnyElement) -> Seg {
    let id = id.into();
    Box::new(move |corners| {
        shape(div().id(id).p(px(16.)).bg(c(ColorRole::SURFACE_CONTAINER)), corners).child(content).into_any_element()
    })
}

/// A card with a title, a description and a control under them (a button group, swatches).
fn choice_card(id: &'static str, title: &'static str, desc: &'static str, control: AnyElement) -> Seg {
    card(
        id,
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().flex().flex_col().gap(px(2.)).child(title_text(title)).child(desc_text(desc)))
            .child(control)
            .into_any_element(),
    )
}

/// A list item with a switch; clicking the row toggles it.
fn switch_row(id: &'static str, title: &'static str, desc: Option<&'static str>, on: bool, f: Handler) -> Seg {
    let mut row = Row::new(id, title).switch(on);
    if let Some(d) = desc {
        row = row.desc(d);
    }
    row.on_click(f)
}

/// The account colour as the kit's nearest category tint.
fn tint_for(color: u32) -> Tint {
    match color & 0xFFFFFF {
        0x5BC0EB => Tint::Blue,
        0x43A047 => Tint::Green,
        0xF9A825 | 0x8D6E63 => Tint::Amber,
        0xF4511E => Tint::Orange,
        0xE91E63 => Tint::Pink,
        0x26A69A => Tint::Teal,
        _ => Tint::Purple,
    }
}

/// One settings row, as the kit's list item: icon, title, description, and a chevron, a
/// switch or a short text on the right.
struct Row {
    id: SharedString,
    title: SharedString,
    desc: Option<SharedString>,
    icon: Option<&'static str>,
    tint: Option<(&'static str, Tint)>,
    trailing_text: Option<SharedString>,
    switch: Option<bool>,
    chevron: bool,
    more: bool,
    selected: bool,
}

impl Row {
    fn new(id: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            desc: None,
            icon: None,
            tint: None,
            trailing_text: None,
            switch: None,
            chevron: false,
            more: false,
            selected: false,
        }
    }

    fn icon(mut self, name: &'static str) -> Self {
        self.icon = Some(name);
        self
    }

    /// An icon in a tinted circle (status, account colour, destructive actions).
    fn tint(mut self, name: &'static str, tint: Tint) -> Self {
        self.tint = Some((name, tint));
        self
    }

    fn desc(mut self, d: impl Into<SharedString>) -> Self {
        self.desc = Some(d.into());
        self
    }

    fn trailing_text(mut self, t: impl Into<SharedString>) -> Self {
        self.trailing_text = Some(t.into());
        self
    }

    fn switch(mut self, on: bool) -> Self {
        self.switch = Some(on);
        self
    }

    /// A "more" icon on the right (the row opens a menu).
    fn icon_trailing_more(mut self) -> Self {
        self.more = true;
        self
    }

    fn chevron(mut self) -> Self {
        self.chevron = true;
        self
    }

    /// A destructive action: its icon in the error tint.
    fn danger(mut self) -> Self {
        if let Some(i) = self.icon.take() {
            self.tint = Some((i, Tint::Danger));
        }
        self
    }

    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn item(self) -> ListItem {
        let mut item =
            ListItem::new(self.id, tr(&self.title)).container(ColorRole::SURFACE_CONTAINER).selected(self.selected);
        if let Some(d) = self.desc {
            item = item.supporting(tr(&d));
        }
        if let Some((name, tint)) = self.tint {
            item = item.leading(ListLeading::Tinted(sym(name), tint, 40.));
        } else if let Some(name) = self.icon {
            item = item.leading(ListLeading::Icon(sym(name)));
        }
        if let Some(on) = self.switch {
            item = item.trailing(ListTrailing::Switch(on));
        } else if self.chevron {
            item = item.trailing(ListTrailing::Icon(sym("chevron_right")));
        } else if self.more {
            item = item.trailing(ListTrailing::Icon(sym("more_vert")));
        }
        if let Some(t) = self.trailing_text {
            item = item.trailing_text(tr(&t));
        }
        item
    }

    /// A row you can click.
    fn on_click(self, f: Handler) -> Seg {
        let item = self.item().on_click(move |_, window, cx| f(window, cx));
        Box::new(move |corners| item.segment(corners).into_any_element())
    }

    /// A row that only shows something.
    fn plain(self) -> Seg {
        let item = self.item();
        Box::new(move |corners| item.segment(corners).into_any_element())
    }
}

/// One entry of the settings navigation: the kit's list item, segmented within its group.
#[allow(clippy::too_many_arguments)]
fn nav_item(
    id: SharedString,
    ic: &'static str,
    title: &str,
    sub: &str,
    selected: bool,
    danger: bool,
    corners: OuterCorners,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    ListItem::new(id, tr(title))
        .supporting(tr(sub))
        .leading(if danger { ListLeading::Tinted(sym(ic), Tint::Danger, 40.) } else { ListLeading::Icon(sym(ic)) })
        .container(ColorRole::SURFACE_CONTAINER)
        .selected(selected)
        .segment(if selected { [true; 4] } else { corners })
        .on_click(on_click)
        .into_any_element()
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = section_title(self.section);
        let body = match self.section {
            Section::Accounts => self.accounts_section(cx),
            Section::Profile => self.profile_section(cx),
            Section::Connections => self.connections_section(cx),
            Section::Security => self.security_section(cx),
            Section::Notifications => self.notifications_section(cx),
            Section::Voice => self.voice_section(cx),
            Section::Appearance => self.appearance_section(cx),
            Section::Chat => self.chat_section(cx),
            Section::Shortcuts => self.shortcuts_section(cx),
            Section::Application => self.application_section(cx),
            Section::About => self.about_section(cx),
        };
        let key_dialog = self.show_key.clone().map(|key| {
            let copy = key.clone();
            MaterialDialog::new("recovery-key")
                .modal(true)
                .width(480.)
                .headline(tr("Your recovery key"))
                .supporting_text(tr("Keep it somewhere safe, like a password manager. It unlocks your encrypted history on new devices."))
                .content(
                    div().mx(px(24.)).p(px(12.)).rounded(px(12.)).bg(c(SURFACE_HIER)).font_family(crate::theme::mono_font(cx)).text_size(px(15.)).child(key),
                )
                .action(MaterialButton::new("key-copy").variant(ButtonVariant::Text).child(tr("Copy")).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))
                }))
                .action(MaterialButton::new("key-done").variant(ButtonVariant::Filled).child(tr("I've saved it")).on_click(cx.listener(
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
                .headline(tr("Are you sure?"))
                .supporting_text(q.clone())
                .action(MaterialButton::new("sc-no").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.confirm = None;
                        cx.notify();
                    }),
                ))
                .action(MaterialButton::new("sc-yes").variant(ButtonVariant::Filled).child(tr("Continue")).on_click(
                    cx.listener(|this, _, window, cx| {
                        if let Some((_, f)) = this.confirm.take() {
                            f(this, window, cx);
                        }
                        cx.notify();
                    }),
                ))
        });
        let compact = crate::theme::is_compact(window);
        let notice = self.notice.clone().map(|n| {
            div().px(px(16.)).pt(px(16.)).child(
                typo(
                    div().p(px(16.)).rounded(px(20.)).bg(c(PRIMARY_CONT)).text_color(c(ON_PRIMARY_CONT)),
                    TypeRole::BodyMedium,
                )
                .child(n),
            )
        });
        if compact {
            let inset = crate::os::safe_area();
            let vw = f32::from(window.viewport_size().width).max(320.0);

            // Lampcord PhoenixPageTransitions: 300ms standard cubic-bezier (0.4, 0, 0.2, 1).
            // `detail_t`: 0.0 = category list visible, 1.0 = detail page visible.
            let detail_t = match self.detail_anim {
                Some((entering, start)) => {
                    let raw = (start.elapsed().as_secs_f32() / 0.30).clamp(0.0, 1.0);
                    if raw >= 1.0 {
                        self.detail_anim = None;
                        if entering { 1.0 } else { 0.0 }
                    } else {
                        window.request_animation_frame();
                        // Approximate cubic-bezier(0.4, 0, 0.2, 1) with smooth fast-out-slow-in.
                        let eased = 1.0 - (1.0 - raw).powi(3);
                        if entering { eased } else { 1.0 - eased }
                    }
                }
                None => if self.mobile_detail { 1.0 } else { 0.0 },
            };

            let show_list_layer = detail_t < 0.999;
            let show_detail_layer = detail_t > 0.001;

            let list_layer = if show_list_layer {
                let list_x = -detail_t * (vw / 3.0);
                let list_header = div()
                    .h(px(60.))
                    .flex_none()
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        IconButton::new("settings-close-back", sym("arrow_back"), "Back")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                    )
                    .child(
                        typo(div().flex_1().min_w(px(0.)).truncate(), TypeRole::HeadlineSmall)
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(tr("Settings")),
                    );
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(list_x))
                        .w(px(vw))
                        .flex()
                        .flex_col()
                        .pt(px(inset.top))
                        .pb(px(inset.bottom))
                        .pl(px(inset.left))
                        .pr(px(inset.right))
                        .bg(c(BG))
                        .child(list_header)
                        .child(self.render_nav(true, window, cx)),
                )
            } else {
                None
            };

            let detail_layer = if show_detail_layer {
                let detail_x = (1.0 - detail_t) * vw;
                let detail_header = div()
                    .h(px(60.))
                    .flex_none()
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        IconButton::new("settings-back", sym("arrow_back"), "Back").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.mobile_detail = false;
                                this.detail_anim = Some((false, std::time::Instant::now()));
                                this.notice = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        typo(div().flex_1().min_w(px(0.)).truncate(), TypeRole::TitleLarge)
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(tr(title)),
                    )
                    .child(
                        IconButton::new("settings-close", sym("close"), "Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                    );
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(detail_x))
                        .w(px(vw))
                        .flex()
                        .flex_col()
                        .pt(px(inset.top))
                        .pb(px(inset.bottom))
                        .pl(px(inset.left))
                        .pr(px(inset.right))
                        .bg(c(BG))
                        .when(detail_t < 0.999, |d| d.shadow(gpui_kit_material::tokens::elevation::level3()))
                        .child(detail_header)
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(0.))
                                .mx(px(8.))
                                .mb(px(8.))
                                .rounded(px(24.))
                                .bg(c(SURFACE))
                                .overflow_hidden()
                                .relative()
                                .child(
                                    div()
                                        .id("settings-scroll")
                                        .size_full()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.page_scroll)
                                        .children(notice)
                                        .child(div().w_full().child(body))
                                        .child(div().h(px(24.)).flex_none()),
                                )
                                .children(edge_fades_rounded(SURFACE, scroll_overflow(&self.page_scroll), 24.)),
                        ),
                )
            } else {
                None
            };

            return div()
                .size_full()
                .relative()
                .overflow_hidden()
                .bg(c(BG))
                .text_color(c(ON))
                .children(list_layer)
                .children(detail_layer)
                .children(key_dialog)
                .children(confirm);
        }

        let nav = self.render_nav(false, window, cx);
        div()
            .size_full()
            .flex()
            .rounded(px(32.))
            .bg(c(BG))
            .child(nav)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .pr(px(12.))
                    .pb(px(12.))
                    .child(
                        div()
                            .h(px(80.))
                            .flex_none()
                            .pl(px(32.))
                            .pr(px(8.))
                            .flex()
                            .items_center()
                            .child(
                                typo(div().flex_1().min_w(px(0.)).truncate(), TypeRole::HeadlineMedium)
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(tr(title)),
                            )
                            .child(
                                IconButton::new("settings-close", sym("close"), "Close")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .rounded(px(28.))
                            .bg(c(SURFACE))
                            .overflow_hidden()
                            .relative()
                            .child(
                                div()
                                    .id("settings-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.page_scroll)
                                    .children(notice)
                                    .child(enter(
                                        div().w_full().child(body),
                                        ("settings-page", self.section as usize),
                                        12.,
                                    ))
                                    // Padding on a scrolling column isn't scrollable: a spacer lets the
                                    // last row scroll fully into view.
                                    .child(div().h(px(24.)).flex_none()),
                            )
                            .children(edge_fades_rounded(SURFACE, scroll_overflow(&self.page_scroll), 28.)),
                    ),
            )
            .children(key_dialog)
            .children(confirm)
    }
}

/// Disk usage split into Media cache, Crypto/SQLite stores, and Temp/log files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StorageBreakdown {
    media_bytes: u64,
    store_bytes: u64,
    temp_bytes: u64,
}

impl StorageBreakdown {
    fn total_bytes(&self) -> u64 {
        self.media_bytes.saturating_add(self.store_bytes).saturating_add(self.temp_bytes)
    }

    fn measure(paths: &accord_core::Paths) -> Self {
        let mut out = Self::default();
        // Media caches under <cache>/*/media or <cache>/media.
        if let Ok(entries) = std::fs::read_dir(&paths.cache) {
            for e in entries.flatten() {
                let p = e.path();
                if p.file_name().and_then(|n| n.to_str()) == Some("media") {
                    out.media_bytes += dir_size(&p);
                } else if p.is_dir() {
                    let media = p.join("media");
                    if media.exists() {
                        out.media_bytes += dir_size(&media);
                    }
                    // Remaining files under cache count as temp unless SQLite store.
                    out.temp_bytes += dir_size_excluding(&p, &media);
                } else if let Ok(m) = e.metadata() {
                    out.temp_bytes += m.len();
                }
            }
        }
        // Logs directory counts toward temp/logs.
        let logs = paths.log_dir();
        if logs.exists() && !logs.starts_with(&paths.cache) {
            out.temp_bytes += dir_size(&logs);
        }
        // Data directory (excluding logs) is the crypto/SQLite store & account state.
        out.store_bytes = dir_size_excluding(&paths.data, &logs);
        out
    }
}

fn dir_size(path: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size(&p));
        } else if let Ok(m) = e.metadata() {
            total = total.saturating_add(m.len());
        }
    }
    total
}

fn dir_size_excluding(path: &std::path::Path, exclude: &std::path::Path) -> u64 {
    if path == exclude {
        return 0;
    }
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else { return 0 };
    for e in entries.flatten() {
        let p = e.path();
        if p == exclude {
            continue;
        }
        if p.is_dir() {
            total = total.saturating_add(dir_size_excluding(&p, exclude));
        } else if let Ok(m) = e.metadata() {
            total = total.saturating_add(m.len());
        }
    }
    total
}

fn fmt_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn clear_media_cache(paths: &accord_core::Paths) -> usize {
    let mut removed = 0usize;
    if let Ok(entries) = std::fs::read_dir(&paths.cache) {
        for e in entries.flatten() {
            let p = e.path();
            if p.file_name().and_then(|n| n.to_str()) == Some("media") {
                if std::fs::remove_dir_all(&p).is_ok() {
                    removed += 1;
                }
            } else if p.join("media").exists() && std::fs::remove_dir_all(p.join("media")).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn clear_temp_and_logs(paths: &accord_core::Paths) -> usize {
    let mut removed = 0usize;
    let logs = paths.log_dir();
    if let Ok(entries) = std::fs::read_dir(&logs) {
        for e in entries.flatten() {
            let p = e.path();
            let ok = if p.is_dir() { std::fs::remove_dir_all(&p).is_ok() } else { std::fs::remove_file(&p).is_ok() };
            if ok {
                removed += 1;
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&paths.cache) {
        for e in entries.flatten() {
            let p = e.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name == "media" {
                continue;
            }
            if p.is_file() && std::fs::remove_file(&p).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Strip Matrix access/refresh tokens, Bearer headers, passwords, and secrets from debug logs.
fn redact_debug_log(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for line in input.lines() {
        let mut clean = line.to_owned();
        for prefix in [
            "syt_",
            "syr_",
            "mda_",
            "Bearer ",
            "access_token=",
            "access_token\":\"",
            "refresh_token=",
            "refresh_token\":\"",
            "password=",
            "password\":\"",
        ] {
            while let Some(idx) = clean.find(prefix) {
                let start = idx + prefix.len();
                let end = clean[start..]
                    .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '&' | ',' | '}' | ')'))
                    .map(|off| start + off)
                    .unwrap_or(clean.len());
                if clean[start..end].starts_with("[REDACTED]") {
                    break;
                }
                clean.replace_range(start..end, "[REDACTED]");
            }
        }
        out.push_str(&clean);
        out.push('\n');
    }
    out
}

fn export_redacted_logs(
    paths: &accord_core::Paths,
    accounts: usize,
    dnd: bool,
) -> std::io::Result<std::path::PathBuf> {
    let logs_dir = paths.log_dir();
    std::fs::create_dir_all(&logs_dir)?;
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let out_path = logs_dir.join(format!("accord-debug-redacted-{ts}.log"));
    let storage = StorageBreakdown::measure(paths);

    let mut report = format!(
        "Accord Debug Diagnostics (redacted)\n\
         Version: {}\n\
         OS/Arch: {}/{}\n\
         Accounts: {accounts}\n\
         Do Not Disturb: {dnd}\n\
         Online: {}\n\
         Storage: total={} (media={}, store={}, temp={})\n\
         ----------------------------------------\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::os::network_online(),
        fmt_bytes(storage.total_bytes()),
        fmt_bytes(storage.media_bytes),
        fmt_bytes(storage.store_bytes),
        fmt_bytes(storage.temp_bytes),
    );

    if let Ok(entries) = std::fs::read_dir(&logs_dir) {
        let mut files: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p != &out_path
                    && !p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("accord-debug-redacted-"))
            })
            .collect();
        files.sort();
        for f in files.into_iter().rev().take(3) {
            if let Ok(raw) = std::fs::read_to_string(&f) {
                let tail = if raw.len() > 65_536 { &raw[raw.len() - 65_536..] } else { &raw };
                report.push_str(&format!("\n=== {} ===\n", f.file_name().and_then(|n| n.to_str()).unwrap_or("log")));
                report.push_str(&redact_debug_log(tail));
            }
        }
    }
    std::fs::write(&out_path, report)?;
    Ok(out_path)
}

#[cfg(test)]
mod diagnostics_tests {
    use super::{fmt_bytes, redact_debug_log};

    #[test]
    fn redacts_tokens_and_passwords() {
        let raw = "Authorization: Bearer secret_jwt_123\n\
                   token=syt_YWJjMTIz_xyz_456&ok=1\n\
                   {\"access_token\":\"abc999\",\"password\":\"hunter2\"}";
        let red = redact_debug_log(raw);
        assert!(!red.contains("secret_jwt_123"));
        assert!(!red.contains("YWJjMTIz"));
        assert!(!red.contains("abc999"));
        assert!(!red.contains("hunter2"));
        assert!(red.contains("[REDACTED]"));
        assert!(red.contains("&ok=1"));
    }

    #[test]
    fn formats_byte_sizes() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2 KB");
        assert_eq!(fmt_bytes(5 * 1024 * 1024), "5.0 MB");
    }
}
