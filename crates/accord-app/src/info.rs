//! The room info panel beside a conversation: members (and a person's details with
//! moderation), the room's settings, and banned users.

use std::sync::Arc;

use accord_core::{AccountManager, KnockInfo, MemberInfo, RoomKey, RoomPermissions, RoomSettings, RoomSummary};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, SharedString, Window};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit_material::{
    prelude::*,
    tokens::{shape::list_corners, typography::TypeRole},
};
use tokio::runtime::Handle;

use crate::{
    avatars::{avatar_or_image, AvatarStore},
    bridge::on_backend,
    theme::*,
};

/// "1 hour", "1 day", "1 week", …
pub fn fmt_duration(ms: u64) -> String {
    let s = ms / 1000;
    let (n, unit) = match s {
        s if s >= 604_800 && s % 604_800 == 0 => (s / 604_800, "week"),
        s if s >= 86_400 => (s / 86_400, "day"),
        s if s >= 3_600 => (s / 3_600, "hour"),
        s if s >= 60 => (s / 60, "minute"),
        s => (s, "second"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

pub enum InfoEvent {
    Close,
    /// Open (or start) a DM with this user on this account.
    Message(RoomKey, String),
    /// Verify this person (emoji comparison).
    Verify(RoomKey, String),
    /// Show this member's user card where they were clicked (desktop layout).
    UserCard(RoomKey, MemberInfo, gpui::Point<gpui::Pixels>),
    /// Show the room's poll history (active / ended) in the conversation.
    PollHistory(RoomKey),
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Members,
    Settings,
    Banned,
}

pub struct RoomInfoView {
    mgr: Arc<AccountManager>,
    rt: Handle,
    avatars: Entity<AvatarStore>,
    summary: RoomSummary,
    tab: Tab,
    members: Vec<MemberInfo>,
    banned: Vec<MemberInfo>,
    /// Pending requests to join (knock rooms).
    knocks: Vec<KnockInfo>,
    /// Optional reason sent with a declined join request.
    decline_reason: Entity<InputState>,
    perms: RoomPermissions,
    settings: Option<RoomSettings>,
    /// The level each action needs (see `Account::role_levels`).
    levels: Vec<(String, i64)>,
    /// The room's widgets (in-app on Android, in the browser elsewhere).
    widgets: Vec<accord_core::Widget>,
    filter: Entity<InputState>,
    selected: Option<MemberInfo>,
    name: Entity<InputState>,
    topic: Entity<InputState>,
    address: Entity<InputState>,
    invite: Entity<InputState>,
    upgrade_to: Entity<InputState>,
    notice: Option<String>,
    confirm: Option<(String, Confirmed)>,
    /// An action confirmed in the dialog, run on the next frame.
    pending: Option<PendingAct>,
    pending_done: &'static str,
}

/// What runs when the person confirms.
type Confirmed = Box<dyn Fn(&mut RoomInfoView, &mut Context<RoomInfoView>)>;

type PendingAct = Box<
    dyn FnOnce(Arc<accord_core::Account>, RoomKey) -> futures::future::BoxFuture<'static, accord_core::Result<()>>
        + Send,
>;

impl EventEmitter<InfoEvent> for RoomInfoView {}

impl RoomInfoView {
    pub fn new(
        mgr: Arc<AccountManager>,
        rt: Handle,
        avatars: Entity<AvatarStore>,
        summary: RoomSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&avatars, |_, _, cx| cx.notify()).detach();
        let filter = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe(&filter, |_: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            mgr,
            rt,
            avatars,
            summary,
            tab: Tab::Members,
            members: Vec::new(),
            banned: Vec::new(),
            knocks: Vec::new(),
            decline_reason: cx.new(|cx| InputState::new(window, cx)),
            perms: RoomPermissions::default(),
            levels: Vec::new(),
            widgets: Vec::new(),
            settings: None,
            filter,
            selected: None,
            name: cx.new(|cx| InputState::new(window, cx)),
            topic: cx.new(|cx| InputState::new(window, cx)),
            address: cx.new(|cx| InputState::new(window, cx)),
            invite: cx.new(|cx| InputState::new(window, cx)),
            upgrade_to: cx.new(|cx| InputState::new(window, cx).default_value("11")),
            notice: None,
            confirm: None,
            pending: None,
            pending_done: "",
        };
        this.reload(window, cx);
        this
    }

    pub fn room(&self) -> &RoomKey {
        &self.summary.key
    }

    /// Show the members tab, where pending join requests are listed first.
    pub fn show_join_requests(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Members;
        self.selected = None;
        cx.notify();
    }

    /// Fetch members, bans, permissions and settings.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (mgr, key) = (self.mgr.clone(), self.summary.key.clone());
        let task = on_backend(&self.rt, async move {
            let a = mgr.account(&key.account)?;
            Ok::<_, accord_core::Error>((
                a.members(&key.room).await?,
                a.banned(&key.room).await.unwrap_or_default(),
                a.permissions(&key.room).await.unwrap_or_default(),
                a.room_settings(&key.room).await.ok(),
                a.role_levels(&key.room).await.unwrap_or_default(),
                a.widgets(&key.room).await.unwrap_or_default(),
                a.knock_requests(&key.room).await.unwrap_or_default(),
            ))
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Some(Ok((members, banned, perms, settings, levels, widgets, knocks))) = task.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(s) = &settings {
                        this.name.update(cx, |i, cx| i.set_value(s.name.clone(), window, cx));
                        this.topic.update(cx, |i, cx| i.set_value(s.topic.clone(), window, cx));
                    }
                    this.members = members;
                    this.banned = banned;
                    this.perms = perms;
                    this.settings = settings;
                    this.levels = levels;
                    this.widgets = widgets;
                    this.knocks = knocks;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Run an account call, then show its outcome and reload.
    fn act<F>(&mut self, done: &'static str, window: &mut Window, cx: &mut Context<Self>, f: F)
    where
        F: FnOnce(Arc<accord_core::Account>, RoomKey) -> futures::future::BoxFuture<'static, accord_core::Result<()>>
            + Send
            + 'static,
    {
        let (mgr, key) = (self.mgr.clone(), self.summary.key.clone());
        let task = on_backend(&self.rt, async move { f(mgr.account(&key.account)?, key).await });
        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.notice = Some(match res {
                    Some(Ok(())) => done.to_owned(),
                    Some(Err(e)) => format!("Couldn't do that: {e}"),
                    None => "Couldn't do that".into(),
                });
                this.reload(window, cx);
            });
        })
        .detach();
    }

    fn ask(&mut self, question: String, then: impl Fn(&mut Self, &mut Context<Self>) + 'static) {
        self.confirm = Some((question, Box::new(then)));
    }

    // ---- members ---------------------------------------------------------------------------

    fn member_row(&self, m: &MemberInfo, corners: OuterCorners, cx: &mut Context<Self>) -> impl IntoElement {
        let image = self.avatars.update(cx, |a, cx| a.get(self.summary.key.account, m.avatar_url.as_deref(), cx));
        let r = |o: bool| px(if o { 16. } else { 4. });
        let pick = m.clone();
        div()
            .id(SharedString::from(format!("member-{}", m.user_id)))
            .accessible(gpui::Role::Button, m.name().to_owned())
            .px(px(12.))
            .py(px(6.))
            .flex()
            .items_center()
            .gap(px(12.))
            .bg(c(SURFACE_HI))
            .rounded_tl(r(corners[0]))
            .rounded_tr(r(corners[1]))
            .rounded_br(r(corners[2]))
            .rounded_bl(r(corners[3]))
            .cursor_pointer()
            .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SURFACE_HIER))))
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                // Desktop: the same user card as in the conversation, beside the click. Phones
                // (full-screen panel): the person page here.
                if crate::theme::is_compact(window) {
                    this.selected = Some(pick.clone());
                } else {
                    cx.emit(InfoEvent::UserCard(this.summary.key.clone(), pick.clone(), ev.position()));
                }
                cx.notify();
            }))
            .child(avatar_or_image(image, &m.user_id, m.name(), 36.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(typo(div().truncate(), TypeRole::BodyLarge).child(m.name().to_owned()))
                    .child(typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodySmall).child(
                        if m.membership == "invite" { format!("Invited · {}", m.user_id) } else { m.user_id.clone() },
                    )),
            )
            .when_some(m.role(), |d, role| {
                d.child(
                    typo(
                        div().px(px(8.)).py(px(2.)).rounded_full().bg(c(ColorRole::SECONDARY_CONTAINER)),
                        TypeRole::LabelSmall,
                    )
                    .text_color(c(ColorRole::ON_SECONDARY_CONTAINER))
                    .child(role),
                )
            })
    }

    fn render_members(&self, cx: &mut Context<Self>) -> AnyElement {
        let q = self.filter.read(cx).value().trim().to_lowercase();
        let shown: Vec<&MemberInfo> = self
            .members
            .iter()
            .filter(|m| q.is_empty() || m.name().to_lowercase().contains(&q) || m.user_id.to_lowercase().contains(&q))
            .collect();
        // Large rooms: build only the first rows; searching narrows to the rest.
        const SHOW: usize = 200;
        let more = shown.len().saturating_sub(SHOW);
        let shown: Vec<&MemberInfo> = shown.into_iter().take(SHOW).collect();
        let n = shown.len();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .when(self.perms.invite, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().flex_1().child(
                                TextField::new("invite-field", &self.invite)
                                    .outlined()
                                    .label(tr("Invite @name:server"))
                                    .w_full(),
                            ),
                        )
                        .child(
                            MaterialButton::new("invite-go")
                                .variant(ButtonVariant::Tonal)
                                .child(tr("Invite"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let user = this.invite.read(cx).value().trim().to_owned();
                                    if !user.starts_with('@') {
                                        this.notice = Some("Type a full ID, like @name:server".into());
                                        cx.notify();
                                        return;
                                    }
                                    this.invite.update(cx, |s, cx| s.set_value("", window, cx));
                                    this.act("Invited", window, cx, move |a, k| {
                                        Box::pin(async move { a.invite(&k.room, &user).await })
                                    });
                                })),
                        ),
                )
            })
            .children(self.render_knocks(cx))
            .child(
                TextField::new("member-filter", &self.filter)
                    .outlined()
                    .label(format!("Search {} members", self.members.len()))
                    .w_full(),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(shown.iter().enumerate().map(|(i, m)| self.member_row(m, list_corners(i, n), cx))),
            )
            .when(more > 0, |d| {
                d.child(
                    typo(div().px(px(16.)).text_color(c(ON_VAR)), TypeRole::BodySmall)
                        .child(format!("And {more} more. Search to find someone.")),
                )
            })
            .into_any_element()
    }

    /// Pending join requests with Approve / Decline (moderators only).
    fn render_knocks(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.knocks.is_empty() || !(self.perms.invite || self.perms.kick) {
            return None;
        }
        let rows = self.knocks.iter().map(|k| {
            let image = self.avatars.update(cx, |a, cx| a.get(self.summary.key.account, k.avatar_url.as_deref(), cx));
            let (ua, ud) = (k.user_id.clone(), k.user_id.clone());
            let when = k
                .timestamp
                .and_then(|t| chrono::DateTime::from_timestamp_millis(t as i64))
                .map(|d| d.with_timezone(&chrono::Local).format("%b %e, %H:%M").to_string());
            div()
                .id(SharedString::from(format!("knock-{}", k.user_id)))
                .px(px(12.))
                .py(px(8.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(16.))
                .bg(c(SURFACE_HI))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(avatar_or_image(image, &k.user_id, k.name(), 36.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .child(typo(div().truncate(), TypeRole::BodyLarge).child(k.name().to_owned()))
                                .child(
                                    typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodySmall).child(
                                        match &when {
                                            Some(w) => format!("{} · {w}", k.user_id),
                                            None => k.user_id.clone(),
                                        },
                                    ),
                                ),
                        ),
                )
                .when_some(k.reason.clone().filter(|r| !r.trim().is_empty()), |d, r| {
                    d.child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(format!("\u{201c}{r}\u{201d}")))
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .when(self.perms.kick, |d| {
                            d.child(
                                MaterialButton::new(SharedString::from(format!("knock-decline-{ud}")))
                                    .variant(ButtonVariant::Text)
                                    .child(tr("Decline"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let u = ud.clone();
                                        let reason = this.decline_reason.read(cx).value().trim().to_owned();
                                        this.act("Request declined", window, cx, move |a, k| {
                                            Box::pin(async move {
                                                let reason = (!reason.is_empty()).then_some(reason);
                                                a.decline_knock(&k.room, &u, reason.as_deref()).await
                                            })
                                        });
                                    })),
                            )
                        })
                        .when(self.perms.invite, |d| {
                            d.child(
                                MaterialButton::new(SharedString::from(format!("knock-approve-{ua}")))
                                    .variant(ButtonVariant::Tonal)
                                    .child(tr("Approve"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let u = ua.clone();
                                        this.act("Request approved", window, cx, move |a, k| {
                                            Box::pin(async move { a.approve_knock(&k.room, &u).await })
                                        });
                                    })),
                            )
                        }),
                )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(typo(div(), TypeRole::TitleSmall).child(format!("Join requests ({})", self.knocks.len())))
                .when(self.perms.kick, |d| {
                    d.child(
                        TextField::new("knock-decline-reason", &self.decline_reason)
                            .outlined()
                            .label(tr("Reason for declining (optional)"))
                            .w_full(),
                    )
                })
                .children(rows)
                .into_any_element(),
        )
    }

    /// One person: profile, message, ignore, and (with permission) role, remove and ban.
    fn render_person(&self, m: &MemberInfo, cx: &mut Context<Self>) -> AnyElement {
        let image = self.avatars.update(cx, |a, cx| a.get(self.summary.key.account, m.avatar_url.as_deref(), cx));
        let me =
            self.mgr.account(&self.summary.key.account).ok().and_then(|a| a.client().user_id().map(|u| u.to_string()));
        let is_me = me.as_deref() == Some(m.user_id.as_str());
        let user = m.user_id.clone();
        let mut actions = div().flex().flex_wrap().gap(px(8.));
        if !is_me {
            let (key, u) = (self.summary.key.clone(), user.clone());
            actions = actions.child(
                MaterialButton::new("person-message")
                    .variant(ButtonVariant::Filled)
                    .icon(sym("chat"))
                    .child(tr("Message"))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(InfoEvent::Message(key.clone(), u.clone())))),
            );
            let (key, u) = (self.summary.key.clone(), user.clone());
            actions = actions.child(
                MaterialButton::new("person-verify")
                    .variant(ButtonVariant::Tonal)
                    .icon(sym("verified_user"))
                    .child(tr("Verify"))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(InfoEvent::Verify(key.clone(), u.clone())))),
            );
            let (u, ignored) = (user.clone(), m.is_ignored);
            actions = actions.child(
                MaterialButton::new("person-ignore")
                    .variant(ButtonVariant::Tonal)
                    .icon(sym(if ignored { "visibility" } else { "visibility_off" }))
                    .child(if ignored { "Stop ignoring" } else { "Ignore" })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let u = u.clone();
                        if ignored {
                            this.act("No longer ignored", window, cx, move |a, _| {
                                Box::pin(async move { a.unignore_user(&u).await })
                            });
                        } else {
                            this.act("Ignored: you won't see their messages", window, cx, move |a, _| {
                                Box::pin(async move { a.ignore_user(&u).await })
                            });
                        }
                    })),
            );
        }
        let mut moderation = div().flex().flex_col().gap(px(8.));
        if self.perms.change_power_levels && !is_me {
            let level = m.power_level.unwrap_or(100);
            let selected = if level >= 100 {
                "admin"
            } else if level >= 50 {
                "mod"
            } else {
                "member"
            };
            let u = user.clone();
            let this = cx.entity().downgrade();
            moderation =
                moderation.child(typo(div().text_color(c(PRIMARY)), TypeRole::TitleSmall).child(tr("Role"))).child(
                    ConnectedButtonGroup::new("role-group", "Role")
                        .options([("member", tr("Member")), ("mod", tr("Moderator")), ("admin", tr("Admin"))])
                        .selected(selected)
                        .full_width()
                        .on_change(move |value, window, cx| {
                            let level = match value.as_ref() {
                                "admin" => 100,
                                "mod" => 50,
                                _ => 0,
                            };
                            let u = u.clone();
                            let _ = this.update(cx, |this, cx| {
                                this.act("Role changed", window, cx, move |a, k| {
                                    Box::pin(async move { a.set_power_level(&k.room, &u, level).await })
                                });
                            });
                        }),
                );
        }
        if !is_me && (self.perms.kick || self.perms.ban) {
            let mut row = div().flex().gap(px(8.));
            if self.perms.kick {
                let u = user.clone();
                row = row.child(
                    MaterialButton::new("person-kick").variant(ButtonVariant::Outlined).child(tr("Remove")).on_click(
                        cx.listener(move |this, _, _, cx| {
                            let u = u.clone();
                            this.ask(format!("Remove {u} from the room?"), move |this, cx| {
                                let u = u.clone();
                                this.pending = Some(Box::new(move |a, k| {
                                    Box::pin(async move { a.kick(&k.room, &u, None).await })
                                }));
                                this.pending_done = "Removed";
                                cx.notify();
                            });
                            cx.notify();
                        }),
                    ),
                );
            }
            if self.perms.ban {
                let u = user.clone();
                row = row.child(
                    MaterialButton::new("person-ban").variant(ButtonVariant::Outlined).child(tr("Ban")).on_click(
                        cx.listener(move |this, _, _, cx| {
                            let u = u.clone();
                            this.ask(format!("Ban {u}? They won't be able to rejoin."), move |this, cx| {
                                let u = u.clone();
                                this.pending =
                                    Some(Box::new(move |a, k| Box::pin(async move { a.ban(&k.room, &u, None).await })));
                                this.pending_done = "Banned";
                                cx.notify();
                            });
                            cx.notify();
                        }),
                    ),
                );
            }
            moderation = moderation
                .child(typo(div().text_color(c(PRIMARY)), TypeRole::TitleSmall).child(tr("Moderation")))
                .child(row);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(
                MaterialButton::new("person-back")
                    .variant(ButtonVariant::Text)
                    .icon(sym("arrow_back"))
                    .child(tr("Members"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.selected = None;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .child(avatar_or_image(image, &m.user_id, m.name(), 88.))
                    .child(typo(div(), TypeRole::HeadlineSmall).child(m.name().to_owned()))
                    .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(m.user_id.clone()))
                    .when_some(m.role(), |d, r| {
                        d.child(typo(div().text_color(c(PRIMARY)), TypeRole::LabelLarge).child(r))
                    }),
            )
            .child(actions)
            .child(moderation)
            .into_any_element()
    }

    // ---- settings --------------------------------------------------------------------------

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(s) = self.settings.clone() else {
            return div()
                .flex()
                .justify_center()
                .py(px(24.))
                .child(LoadingIndicator::new("settings-loading", "Loading"))
                .into_any_element();
        };
        let can = self.perms.change_settings;
        let can_pl = self.perms.change_power_levels;
        let heading = |t: &str| typo(div().pt(px(8.)).text_color(c(PRIMARY)), TypeRole::TitleSmall).child(t.to_owned());
        let this = cx.entity().downgrade();
        let mut col = div().flex().flex_col().gap(px(12.));

        // Name, topic, picture.
        col = col
            .child(heading("Room"))
            .child(TextField::new("set-name", &self.name).outlined().label(tr("Name")).disabled(!can).w_full())
            .child(TextField::new("set-topic", &self.topic).outlined().label(tr("Topic")).disabled(!can).w_full());
        if can {
            col = col.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(MaterialButton::new("set-save").variant(ButtonVariant::Filled).child(tr("Save")).on_click(
                        cx.listener(|this, _, window, cx| {
                            let name = this.name.read(cx).value().to_string();
                            let topic = this.topic.read(cx).value().to_string();
                            this.act("Saved", window, cx, move |a, k| {
                                Box::pin(async move {
                                    a.set_room_name(&k.room, &name).await?;
                                    a.set_room_topic(&k.room, &topic).await
                                })
                            });
                        }),
                    ))
                    .child(
                        MaterialButton::new("set-avatar")
                            .variant(ButtonVariant::Tonal)
                            .icon(sym("image"))
                            .child(tr("Change picture"))
                            .on_click(cx.listener(|this, _, window, cx| this.pick_avatar(window, cx))),
                    ),
            );
        }

        // Who can join, and who can read history.
        let this1 = this.clone();
        col = col.child(heading("Who can join")).child(
            ConnectedButtonGroup::new("join-rule", "Who can join")
                .options([("invite", tr("Invite only")), ("knock", tr("Ask to join")), ("public", tr("Anyone"))])
                .selected(match s.join_rule.as_str() {
                    "public" => "public",
                    "knock" => "knock",
                    _ => "invite",
                })
                .full_width()
                .on_change(move |v, window, cx| {
                    if !can {
                        return;
                    }
                    let v = v.to_string();
                    let _ = this1.update(cx, |this, cx| {
                        this.act("Updated who can join", window, cx, move |a, k| {
                            Box::pin(async move { a.set_join_rule(&k.room, &v).await })
                        });
                    });
                }),
        );
        let this2 = this.clone();
        col = col.child(heading("Who can read history")).child(
            ConnectedButtonGroup::new("history", "Who can read history")
                .options([
                    ("joined", tr("Since joining")),
                    ("invited", tr("Since invited")),
                    ("shared", tr("Members")),
                    ("world_readable", tr("Anyone")),
                ])
                .selected(s.history.clone())
                .full_width()
                .on_change(move |v, window, cx| {
                    if !can {
                        return;
                    }
                    let v = v.to_string();
                    let _ = this2.update(cx, |this, cx| {
                        this.act("Updated who can read history", window, cx, move |a, k| {
                            Box::pin(async move { a.set_history_visibility(&k.room, &v).await })
                        });
                    });
                }),
        );

        // Guest access (`m.room.guest_access`).
        let guest_allow = s.guest_access;
        let this3 = this.clone();
        col = col.child(heading("Guest access")).child(if can {
            ConnectedButtonGroup::new("guest-access", "Guest access")
                .options([("forbidden", tr("Forbidden")), ("can_join", tr("Allow guests"))])
                .selected(if guest_allow { "can_join" } else { "forbidden" })
                .full_width()
                .on_change(move |v, window, cx| {
                    let allow = v.as_ref() == "can_join";
                    let _ = this3.update(cx, |this, cx| {
                        this.act("Updated guest access", window, cx, move |a, k| {
                            Box::pin(async move { a.set_guest_access(&k.room, allow).await })
                        });
                    });
                })
                .into_any_element()
        } else {
            typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                .child(if guest_allow { tr("Guests can join this room.") } else { tr("Guest access is disabled.") })
                .into_any_element()
        });

        // Federation status (set at room creation time per Matrix spec).
        col = col.child(heading("Federation")).child(
            typo(div().flex().items_center().gap(px(8.)).text_color(c(ON_VAR)), TypeRole::BodyMedium)
                .child(icon(if s.federated { "public" } else { "domain_disabled" }, 18., if s.federated { PRIMARY } else { ON_VAR }))
                .child(if s.federated {
                    tr("Federated — users on other Matrix servers can join.")
                } else {
                    tr("Not federated — restricted to users on this server.")
                }),
        );

        // Encryption (one way).
        col = col.child(heading("Encryption")).child(if s.encrypted {
            typo(div().flex().items_center().gap(px(8.)), TypeRole::BodyMedium)
                .child(icon("lock", 18., OK))
                .child(tr("Messages are end-to-end encrypted."))
                .into_any_element()
        } else if can {
            MaterialButton::new("enable-e2ee")
                .variant(ButtonVariant::Tonal)
                .icon(sym("lock"))
                .child(tr("Turn on encryption"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ask("Turn on end-to-end encryption? It can't be turned off again.".into(), |this, cx| {
                        this.pending =
                            Some(Box::new(|a, k| Box::pin(async move { a.enable_encryption(&k.room).await })));
                        this.pending_done = "Encryption is on";
                        cx.notify();
                    });
                    cx.notify();
                }))
                .into_any_element()
        } else {
            typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(tr("Not encrypted.")).into_any_element()
        });

        // Address and directory listing.
        col = col.child(heading("Address")).child(
            typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                .child(s.canonical_alias.clone().unwrap_or_else(|| "No address yet".into())),
        );
        if can {
            col = col
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().flex_1().child(
                                TextField::new("set-address", &self.address)
                                    .outlined()
                                    .label(tr("New address (#name)"))
                                    .w_full(),
                            ),
                        )
                        .child(
                            MaterialButton::new("set-address-go")
                                .variant(ButtonVariant::Tonal)
                                .child(tr("Set"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let local = this.address.read(cx).value().trim().to_owned();
                                    if local.is_empty() {
                                        return;
                                    }
                                    this.act("Address set", window, cx, move |a, k| {
                                        Box::pin(async move { a.set_room_address(&k.room, &local).await.map(|_| ()) })
                                    });
                                })),
                        ),
                )
                .child(
                    ListItem::new("publish", tr("List in the public directory"))
                        .supporting(tr("People can find it when they explore your server"))
                        .trailing(ListTrailing::Switch(s.published))
                        .container(SURFACE_HI)
                        .segment([true; 4])
                        .on_click({
                            let this = this.clone();
                            let on = !s.published;
                            move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.act(if on { "Listed" } else { "Unlisted" }, window, cx, move |a, k| {
                                        Box::pin(async move { a.set_published(&k.room, on).await })
                                    });
                                });
                            }
                        }),
                );
        }

        // Beeper: disappearing messages (the bridge applies them on the network).
        if self.summary.bridge.is_some() && can {
            const HOUR: u64 = 3_600_000;
            let current = match self.summary.disappearing_ms {
                None => "off",
                Some(ms) if ms <= HOUR => "hour",
                Some(ms) if ms <= 24 * HOUR => "day",
                Some(_) => "week",
            };
            let this4 = this.clone();
            col = col.child(heading("Disappearing messages")).child(
                ConnectedButtonGroup::new("disappearing", "Disappearing messages")
                    .options([("off", tr("Off")), ("hour", tr("1 hour")), ("day", tr("1 day")), ("week", tr("1 week"))])
                    .selected(current)
                    .full_width()
                    .on_change(move |v, window, cx| {
                        let ms = match v.as_ref() {
                            "hour" => Some(HOUR),
                            "day" => Some(24 * HOUR),
                            "week" => Some(7 * 24 * HOUR),
                            _ => None,
                        };
                        let _ = this4.update(cx, |this, cx| {
                            this.summary.disappearing_ms = ms;
                            this.act("Updated", window, cx, move |a, k| {
                                Box::pin(async move { a.set_disappearing(&k.room, ms).await })
                            });
                        });
                    }),
            );
        }

        // Notifications for this room.
        use accord_core::RoomNotificationMode as Mode;
        let mode = match self.summary.notification_mode {
            None => "default",
            Some(Mode::AllMessages) => "all",
            Some(Mode::MentionsAndKeywordsOnly) => "mentions",
            Some(Mode::Mute) => "mute",
        };
        let this3 = this.clone();
        col = col.child(heading("Notifications")).child(
            ConnectedButtonGroup::new("notify-mode", "Notifications")
                .options([
                    ("default", tr("Default")),
                    ("all", tr("All")),
                    ("mentions", tr("Mentions")),
                    ("mute", tr("Mute")),
                ])
                .selected(mode)
                .full_width()
                .on_change(move |v, window, cx| {
                    let m = match v.as_ref() {
                        "all" => Some(Mode::AllMessages),
                        "mentions" => Some(Mode::MentionsAndKeywordsOnly),
                        "mute" => Some(Mode::Mute),
                        _ => None,
                    };
                    let _ = this3.update(cx, |this, cx| {
                        this.summary.notification_mode = m;
                        this.act("Notifications updated", window, cx, move |a, k| {
                            Box::pin(async move { a.set_notification_mode(&k.room, m).await })
                        });
                    });
                }),
        );

        // Polls: the conversation shows them split into active and ended.
        col = col.child(heading("Polls")).child(
            ListItem::new("poll-history", tr("Poll history"))
                .supporting("Active and ended polls in this room")
                .leading(ListLeading::Icon(sym("ballot")))
                .trailing(ListTrailing::Icon(sym("chevron_right")))
                .density(ListDensity::Compact)
                .segment(list_corners(0, 1))
                .container(SURFACE_HI)
                .on_click(cx.listener(|this, _, _, cx| cx.emit(InfoEvent::PollHistory(this.summary.key.clone())))),
        );

        // Widgets: inside the app on Android (widget API, with an access prompt), else the browser.
        if !self.widgets.is_empty() {
            col = col.child(heading("Widgets"));
            let n = self.widgets.len();
            let mut list = div().flex().flex_col().gap(px(2.));
            for (i, w) in self.widgets.iter().enumerate() {
                let url = w.url.clone();
                let (widget, mgr, rt, key) = (w.clone(), self.mgr.clone(), self.rt.clone(), self.summary.key.clone());
                let ic = match w.kind.as_str() {
                    "jitsi" | "m.jitsi" | "m.call" => "videocam",
                    "etherpad" | "m.etherpad" => "edit_note",
                    "m.custom" | "custom" => "widgets",
                    _ => "widgets",
                };
                list = list.child(
                    ListItem::new(SharedString::from(format!("widget-{}", w.id)), w.name.clone())
                        .supporting(w.url.split('?').next().unwrap_or_default().to_owned())
                        .leading(ListLeading::Icon(sym(ic)))
                        .trailing(ListTrailing::Icon(sym("open_in_new")))
                        .density(ListDensity::Compact)
                        .segment(list_corners(i, n))
                        .container(SURFACE_HI)
                        .on_click(move |_, _, cx| {
                            // Android: inside the app, through the widget API (asking before it
                            // gets access). Elsewhere: in the browser.
                            if crate::os::IN_APP_CALLS {
                                let (widget, mgr, key) = (widget.clone(), mgr.clone(), key.clone());
                                rt.spawn(async move {
                                    if let Err(e) = crate::os::open_widget(mgr, key, widget).await {
                                        tracing::warn!("couldn't open the widget: {e}");
                                    }
                                });
                            } else {
                                cx.open_url(&url);
                            }
                        }),
                );
            }
            col = col.child(list);
        }

        // Who can do what.
        if !self.levels.is_empty() {
            col = col.child(heading("Permissions"));
            for (key, level) in &self.levels {
                let label = match key.as_str() {
                    "events_default" => "Send messages",
                    "invite" => "Invite people",
                    "kick" => "Remove people",
                    "ban" => "Ban people",
                    "redact" => "Delete others' messages",
                    "room_name" => "Change the name",
                    "room_topic" => "Change the topic",
                    "room_avatar" => "Change the picture",
                    "state_default" => "Change settings",
                    "space_child" => "Manage rooms in a space",
                    "users_default" => "New members are",
                    _ => continue,
                };
                let roles: Vec<(String, String)> = {
                    let mut v = vec![
                        ("0".to_owned(), if key == "users_default" { "Members" } else { "Everyone" }.to_owned()),
                        ("50".to_owned(), "Moderators".to_owned()),
                        ("100".to_owned(), "Admins".to_owned()),
                    ];
                    if ![0, 50, 100].contains(level) {
                        v.push((level.to_string(), format!("Level {level}")));
                    }
                    v
                };
                let (this, k) = (this.clone(), key.clone());
                col = col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelLarge).child(label))
                        .child(
                            ConnectedButtonGroup::new(SharedString::from(format!("pl-{key}")), label)
                                .options(roles)
                                .selected(level.to_string())
                                .full_width()
                                .on_change(move |v, window, cx| {
                                    let Ok(n) = v.parse::<i64>() else { return };
                                    if !can_pl {
                                        return;
                                    }
                                    let k = k.clone();
                                    let _ = this.update(cx, |this, cx| {
                                        this.act("Permission changed", window, cx, move |a, room| {
                                            Box::pin(async move { a.set_role_level(&room.room, &k, n).await })
                                        });
                                    });
                                }),
                        ),
                );
            }
        }

        // Room version upgrade.
        if can_pl {
            col = col
                .child(heading("Room version"))
                .child(
                    typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                        .child(format!("Version {}", s.room_version.clone().unwrap_or_else(|| "?".into()))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(120.)).child(TextField::new("upgrade-to", &self.upgrade_to).outlined().label(tr("Upgrade to"))))
                        .child(MaterialButton::new("upgrade-go").variant(ButtonVariant::Outlined).child(tr("Upgrade")).on_click(
                            cx.listener(|this, _, _, cx| {
                                let v = this.upgrade_to.read(cx).value().trim().to_owned();
                                this.ask(
                                    format!("Upgrade to room version {v}? Everyone will be moved to a new room; the old one is closed."),
                                    move |this, cx| {
                                        let v = v.clone();
                                        this.pending = Some(Box::new(move |a, k| Box::pin(async move { a.upgrade_room(&k.room, &v).await })));
                                        this.pending_done = "Upgraded";
                                        cx.notify();
                                    },
                                );
                                cx.notify();
                            }),
                        )),
                );
        }
        col.into_any_element()
    }

    fn pick_avatar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use as room picture".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(path) = paths.pop() {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.act("Picture changed", window, cx, move |a, k| {
                            Box::pin(async move { a.set_room_avatar(&k.room, &path).await })
                        });
                    });
                }
            }
        })
        .detach();
    }

    fn render_banned(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.banned.is_empty() {
            return typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium)
                .child(tr("Nobody is banned."))
                .into_any_element();
        }
        let n = self.banned.len();
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(self.banned.iter().enumerate().map(|(i, m)| {
                let u = m.user_id.clone();
                let mut item = ListItem::new(SharedString::from(format!("banned-{}", m.user_id)), m.name().to_owned())
                    .supporting(m.user_id.clone())
                    .leading(ListLeading::Monogram(initials(m.name())))
                    .density(ListDensity::Compact)
                    .segment(list_corners(i, n))
                    .container(SURFACE_HI);
                if self.perms.ban {
                    item = item.trailing_text("Unban").on_click(cx.listener(move |this, _, window, cx| {
                        let u = u.clone();
                        this.act("Unbanned", window, cx, move |a, k| {
                            Box::pin(async move { a.unban(&k.room, &u).await })
                        });
                    }));
                }
                item
            }))
            .into_any_element()
    }
}

impl Render for RoomInfoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A confirmed action runs now.
        if let Some(f) = self.pending.take() {
            let done = self.pending_done;
            self.act(done, window, cx, f);
        }
        let s = &self.summary;
        let image = self.avatars.update(cx, |a, cx| a.get(s.key.account, s.avatar_url.as_deref(), cx));
        let mut sub = vec![format!("{} members", s.joined_members)];
        if s.is_encrypted {
            sub.push("Encrypted".into());
        }
        let header = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .pt(px(8.))
            .child(avatar_or_image(image, s.key.room.as_str(), &s.name, 72.))
            .child(typo(div(), TypeRole::TitleLarge).child(s.name.clone()))
            .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall).child(sub.join(" · ")))
            .when_some(s.topic.clone(), |d, t| {
                d.child(typo(div().text_color(c(ON_VAR)).px(px(8.)), TypeRole::BodyMedium).child(t))
            });
        let this = cx.entity().downgrade();
        let tabs = ConnectedButtonGroup::new("info-tabs", "Room info")
            .options([("members", tr("Members")), ("settings", tr("Settings")), ("banned", tr("Banned"))])
            .selected(match self.tab {
                Tab::Members => "members",
                Tab::Settings => "settings",
                Tab::Banned => "banned",
            })
            .full_width()
            .on_change(move |v, _, cx| {
                let tab = match v.as_ref() {
                    "settings" => Tab::Settings,
                    "banned" => Tab::Banned,
                    _ => Tab::Members,
                };
                let _ = this.update(cx, |this, cx| {
                    this.tab = tab;
                    this.selected = None;
                    cx.notify();
                });
            });
        // Each tab (and a person's page) fades and rises in when it is switched to.
        let page_id = SharedString::from(match &self.selected {
            Some(m) => format!("info-page-person-{}", m.user_id),
            None => format!("info-page-{}", self.tab as u8),
        });
        let body = match (&self.selected, self.tab) {
            (Some(m), _) => {
                let m = m.clone();
                self.render_person(&m, cx)
            }
            (None, Tab::Members) => self.render_members(cx),
            (None, Tab::Settings) => self.render_settings(cx),
            (None, Tab::Banned) => self.render_banned(cx),
        };
        let confirm = self.confirm.as_ref().map(|(q, _)| {
            MaterialDialog::new("info-confirm")
                .modal(true)
                .width(380.)
                .headline(tr("Are you sure?"))
                .supporting_text(q.clone())
                .action(MaterialButton::new("confirm-no").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.confirm = None;
                        cx.notify();
                    }),
                ))
                .action(
                    MaterialButton::new("confirm-yes").variant(ButtonVariant::Filled).child(tr("Continue")).on_click(
                        cx.listener(|this, _, _, cx| {
                            if let Some((_, f)) = this.confirm.take() {
                                f(this, cx);
                            }
                            cx.notify();
                        }),
                    ),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(64.))
                    .flex_none()
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(c(ColorRole::SURFACE_CONTAINER_LOW))
                    .rounded_t(px(28.))
                    .child(typo(div(), TypeRole::TitleMedium).child(tr("Room info")))
                    .child(
                        IconButton::new("info-close", sym("close"), "Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(InfoEvent::Close))),
                    ),
            )
            .child(
                div()
                    .id("info-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .px(px(16.))
                    .pb(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(header)
                    .child(tabs)
                    .children(
                        self.notice.clone().map(|n| typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall).child(n)),
                    )
                    .child(crate::theme::enter(div().w_full().child(body), page_id, 8.)),
            )
            .children(confirm)
    }
}
