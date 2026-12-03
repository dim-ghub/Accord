//! Discord-style user cards: click someone's avatar or name in the conversation for a card with
//! their picture, name, Matrix ID, network and role, and things to do: message them, mention
//! them, copy their ID, ignore them, and (with the power to) remove or ban them.

use accord_core::{MemberInfo, RoomPermissions};
use gpui::{
    anchored, deferred, div, prelude::*, px, AnyElement, ClipboardItem, Context, MouseButton, Pixels, Point,
    SharedString,
};
use gpui_kit_material::{
    prelude::{ButtonTone, ButtonVariant, IconButton, MaterialButton, MaterialTooltip},
    tokens::typography::TypeRole,
};

use super::{ChatEvent, ChatView};
use crate::{avatars::avatar_or_image, bridge::on_backend, theme::*};

/// The open card: who, where it was opened, and what was looked up about them.
pub(super) struct UserCard {
    pub src: usize,
    pub user_id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    pub pos: Point<Pixels>,
    pub member: Option<MemberInfo>,
    pub perms: Option<RoomPermissions>,
    /// Their presence (online / away) and custom status message, if their server shares it.
    pub presence: Option<accord_core::PresenceInfo>,
    /// "kick" or "ban" after a first click, waiting for the second.
    pub confirm: Option<&'static str>,
}

impl ChatView {
    /// Open the card for `user_id` at `pos`, then fetch their membership and your permissions.
    pub(super) fn open_user_card(
        &mut self,
        src: usize,
        user_id: String,
        name: String,
        avatar_url: Option<String>,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.user_card = Some(UserCard {
            src,
            user_id: user_id.clone(),
            name,
            avatar_url,
            pos,
            member: None,
            perms: None,
            presence: None,
            confirm: None,
        });
        let (mgr, key) = (self.mgr.clone(), self.sources[src].key.clone());
        let task = on_backend(&self.rt, async move {
            let a = mgr.account(&key.account).ok()?;
            let member = a.member(&key.room, &user_id).await.ok().flatten();
            let perms = a.permissions(&key.room).await.ok();
            let presence = a.user_presence(&user_id).await;
            Some((user_id, member, perms, presence))
        });
        cx.spawn(async move |this, cx| {
            if let Some(Some((user, member, perms, presence))) = task.await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(card) = this.user_card.as_mut().filter(|c| c.user_id == user) {
                        card.member = member;
                        card.perms = perms;
                        card.presence = presence;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Open the card for a member of `key` (this conversation, or one of its merged chats),
    /// from elsewhere in the window such as the room info panel.
    pub fn show_member_card(
        &mut self,
        key: &accord_core::RoomKey,
        member: MemberInfo,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let src = self.sources.iter().position(|s| &s.key == key).unwrap_or(0);
        let name = member.name().to_owned();
        let (user, url) = (member.user_id.clone(), member.avatar_url.clone());
        self.open_user_card(src, user, name, url, pos, cx);
        if let Some(c) = self.user_card.as_mut() {
            c.member.get_or_insert(member);
        }
    }

    /// A clickable wrapper that opens `user_id`'s card where it was clicked.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn user_trigger(
        &self,
        id: SharedString,
        src: usize,
        user_id: &str,
        name: &str,
        avatar_url: Option<String>,
        child: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (user, name2) = (user_id.to_owned(), name.to_owned());
        div()
            .id(id)
            .accessible(gpui::Role::Button, format!("{name}: profile"))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_user_card(src, user.clone(), name2.clone(), avatar_url.clone(), ev.position, cx);
                }),
            )
            .child(child)
            .into_any_element()
    }

    pub(super) fn render_user_card(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let card = self.user_card.as_ref()?;
        let (src, user) = (card.src, card.user_id.clone());
        let key = self.sources.get(src)?.key.clone();
        let own = self.sources[src].own_user == user;
        let name = card.member.as_ref().and_then(|m| m.display_name.clone()).unwrap_or_else(|| card.name.clone());
        let url = card.member.as_ref().and_then(|m| m.avatar_url.clone()).or_else(|| card.avatar_url.clone());
        let image = self.avatars.update(cx, |a, cx| a.get(key.account, url.as_deref(), cx));
        let (banner, _) = avatar_roles(&user);
        // Who they are here: role from power level, network from a bridged ID.
        let role = card.member.as_ref().and_then(|m| match m.power_level {
            None => Some("Owner"),
            Some(p) if p >= 100 => Some("Admin"),
            Some(p) if p >= 50 => Some("Moderator"),
            _ => None,
        });
        let network = accord_core::bridge::guess_from_user_id(&user)
            .filter(|b| b.bot.is_none())
            .map(|b| format!("{} {}", tr("On"), b.network_name));
        let ignored = card.member.as_ref().is_some_and(|m| m.is_ignored);
        let perms = card.perms.unwrap_or_default();
        let confirm = card.confirm;
        let presence = card.presence.clone();
        let theirs_lower = card.member.as_ref().and_then(|m| m.power_level).is_some_and(|p| p < 100);

        let chip = |text: String| {
            typo(
                div().px(px(8.)).py(px(2.)).rounded_full().bg(c(SURFACE_HIER)).text_color(c(ON_VAR)),
                TypeRole::LabelMedium,
            )
            .child(text)
        };
        let close = cx.listener(|this, _, _, cx| {
            this.user_card = None;
            cx.notify();
        });

        // Main actions: message and mention (not for yourself).
        let (u1, u2, n2) = (user.clone(), user.clone(), name.clone());
        let account = key.account;
        let actions = (!own).then(|| {
            div()
                .flex()
                .gap(px(8.))
                .child(
                    MaterialButton::new("card-message")
                        .variant(ButtonVariant::Filled)
                        .icon(sym("chat"))
                        .child(tr("Message"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.user_card = None;
                            cx.emit(ChatEvent::MessageUser(account, u1.clone()));
                            cx.notify();
                        })),
                )
                .child(
                    MaterialButton::new("card-mention")
                        .variant(ButtonVariant::Tonal)
                        .icon(sym("alternate_email"))
                        .child(tr("Mention"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let pill = format!("[{n2}](https://matrix.to/#/{u2}) ");
                            this.user_card = None;
                            this.input.update(cx, |st, cx| {
                                let text = st.value().to_string();
                                let sep = if text.is_empty() || text.ends_with(' ') { "" } else { " " };
                                st.set_value(format!("{text}{sep}{pill}"), window, cx);
                                st.focus(window, cx);
                            });
                            cx.notify();
                        })),
                )
        });

        // Smaller actions: copy, ignore, remove, ban.
        let u3 = user.clone();
        let mut tools = div().flex().flex_wrap().gap(px(4.)).child(
            MaterialTooltip::plain("card-copy-tip", tr("Copy user ID")).trigger(
                IconButton::new("card-copy", sym("content_copy"), "Copy user ID")
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(u3.clone()))),
            ),
        );
        if !own {
            let (mgr, rt, u) = (self.mgr.clone(), self.rt.clone(), user.clone());
            tools = tools.child(
                MaterialButton::new("card-ignore")
                    .variant(ButtonVariant::Text)
                    .icon(sym(if ignored { "visibility" } else { "visibility_off" }))
                    .child(tr(if ignored { "Unignore" } else { "Ignore" }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let (mgr, u) = (mgr.clone(), u.clone());
                        rt.spawn(async move {
                            if let Ok(a) = mgr.account(&account) {
                                let _ = if ignored { a.unignore_user(&u).await } else { a.ignore_user(&u).await };
                            }
                        });
                        if let Some(m) = this.user_card.as_mut().and_then(|c| c.member.as_mut()) {
                            m.is_ignored = !ignored;
                        }
                        cx.notify();
                    })),
            );
            for (what, label, ic, allowed) in [
                ("kick", "Remove from room", "person_remove", perms.kick && theirs_lower),
                ("ban", "Ban", "block", perms.ban && theirs_lower),
            ] {
                if !allowed {
                    continue;
                }
                let (mgr, rt, u, room) = (self.mgr.clone(), self.rt.clone(), user.clone(), key.room.clone());
                let armed = confirm == Some(what);
                tools = tools.child(
                    MaterialButton::new(SharedString::from(format!("card-{what}")))
                        .variant(if armed { ButtonVariant::Filled } else { ButtonVariant::Text })
                        .tone(ButtonTone::Danger)
                        .icon(sym(ic))
                        .child(if armed { tr("Click again to confirm") } else { tr(label) })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !armed {
                                if let Some(c) = this.user_card.as_mut() {
                                    c.confirm = Some(what);
                                }
                                cx.notify();
                                return;
                            }
                            let (mgr, u, room) = (mgr.clone(), u.clone(), room.clone());
                            rt.spawn(async move {
                                if let Ok(a) = mgr.account(&account) {
                                    let _ = if what == "ban" {
                                        a.ban(&room, &u, None).await
                                    } else {
                                        a.kick(&room, &u, None).await
                                    };
                                }
                            });
                            this.user_card = None;
                            cx.notify();
                        })),
                );
            }
        }

        let body = div()
            .id("user-card")
            .occlude()
            .w(px(320.))
            .rounded(px(28.))
            .bg(c(SURFACE_HI))
            .shadow(gpui_kit_material::tokens::elevation::level3())
            .overflow_hidden()
            .on_mouse_down_out(close)
            // Banner, then the avatar overlapping it.
            .child(div().h(px(72.)).bg(c(banner)))
            .child(
                div().px(px(20.)).mt(px(-40.)).child(
                    div()
                        .size(px(88.))
                        .rounded_full()
                        .bg(c(SURFACE_HI))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(avatar_or_image(image, &user, &name, 80.)),
                ),
            )
            .child(
                div()
                    .px(px(20.))
                    .pt(px(8.))
                    .pb(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(typo(div().text_color(c(ON)), TypeRole::TitleLarge).child(name.clone()))
                            .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(user.clone())),
                    )
                    // Presence and their custom status message (`status_msg`).
                    .when_some(presence, |d, p| {
                        let (dot, label) = if p.online {
                            (OK, "Online")
                        } else if p.away {
                            (WARN, "Away")
                        } else {
                            (ON_MUTED, "Offline")
                        };
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .px(px(12.))
                                .py(px(8.))
                                .rounded(px(12.))
                                .bg(c(SURFACE_HIER))
                                .child(div().flex_none().size(px(10.)).rounded_full().bg(c(dot)))
                                .child(
                                    typo(div().flex_1().min_w(px(0.)).text_color(c(ON)), TypeRole::BodyMedium).child(
                                        match p.status {
                                            Some(s) => s,
                                            None => tr(label).to_string(),
                                        },
                                    ),
                                ),
                        )
                    })
                    .when(role.is_some() || network.is_some() || own, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .when(own, |d| d.child(chip(tr("You").to_string())))
                                .children(role.map(|r| chip(tr(r).to_string())))
                                .children(network.map(chip)),
                        )
                    })
                    .children(actions)
                    .child(tools),
            );
        let card = self.user_card.as_ref()?;
        let (pos, id) = (card.pos, SharedString::from(format!("user-card-{}-{}", card.src, card.user_id)));
        Some(
            deferred(anchored().position(pos).snap_to_window_with_margin(px(8.)).child(enter_overlay(body, id, 6.)))
                .with_priority(2)
                .into_any_element(),
        )
    }
}
