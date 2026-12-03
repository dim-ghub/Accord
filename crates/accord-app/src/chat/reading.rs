//! Reading the timeline: link handling, spoilers, link previews, polls, state events,
//! typing, read receipts, pinned messages, jumping around, the image viewer and search.

use std::rc::Rc;

use accord_core::{matrix_sdk_ui::timeline::EventTimelineItem, RoomKey, UrlPreview};
use gpui::{div, img, prelude::*, px, AnyElement, Context, SharedString};
use gpui_kit_material::tokens::typography::TypeRole;

use super::{ChatEvent, ChatView, Row};
use crate::{
    bridge::on_backend,
    richtext::{RenderCtx, TextAction},
    theme::*,
};

impl ChatView {
    /// How a message's text renders and where its clicks go.
    pub(super) fn text_ctx(&self, key: &str, cx: &mut Context<Self>) -> RenderCtx {
        let this = cx.entity().downgrade();
        let msg_key = key.to_owned();
        let avatars = self.avatars.clone();
        let account = self.summary.key.account;
        let on_primary = self.body_shape.1 && crate::prefs::Prefs::get(cx).layout != crate::prefs::Layout::Compact;
        RenderCtx {
            id: format!("msg-{key}"),
            text_color: c(if on_primary { ON_PRIMARY_CONT } else { ON }).into(),
            link_color: c(if on_primary { ON_PRIMARY_CONT } else { PRIMARY }).into(),
            mention_bg: c(ColorRole::TERTIARY_CONTAINER).into(),
            code_bg: c(SURFACE_HIER).into(),
            syntax: [
                c(ColorRole::PRIMARY).into(),
                c(ColorRole::TERTIARY).into(),
                c(ColorRole::OUTLINE).into(),
                c(ColorRole::SECONDARY).into(),
                c(ColorRole::ON_SURFACE_VARIANT).into(),
            ],
            revealed: self.revealed.get(key).cloned().unwrap_or_default(),
            on_action: Rc::new(move |action, _window, cx| {
                let msg_key = msg_key.clone();
                let _ = this.update(cx, |this, cx| match action {
                    TextAction::Link(url) => this.open_link(&url, cx),
                    TextAction::Spoiler(n) => {
                        let set = this.revealed.entry(msg_key).or_default();
                        if !set.insert(n) {
                            set.remove(&n);
                        }
                        cx.notify();
                    }
                });
            }),
            image: Rc::new(move |mxc, cx| avatars.update(cx, |a, cx| a.get(account, Some(mxc), cx))),
        }
    }

    /// A clicked link: Matrix links open inside Accord, everything else in the browser.
    pub(super) fn open_link(&mut self, url: &str, cx: &mut Context<Self>) {
        match accord_core::parse_matrix_link(url).filter(|_| url.contains("matrix.to") || url.starts_with("matrix:")) {
            Some(link) => cx.emit(ChatEvent::OpenLink(link)),
            None => cx.open_url(url),
        }
    }

    /// The homeserver's preview card for a link (fetched once, then cached).
    pub(super) fn url_preview(&mut self, url: &str, room: &RoomKey, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !crate::prefs::Prefs::get(cx).url_previews {
            return None;
        }
        match self.previews.get(url) {
            Some(Some(p)) => {
                let p = p.clone();
                Some(self.render_preview(url, &p, room, cx))
            }
            Some(None) => None,
            None => {
                self.previews.insert(url.to_owned(), None);
                let (mgr, account, u) = (self.mgr.clone(), room.account, url.to_owned());
                let task = on_backend(&self.rt, async move { mgr.account(&account)?.url_preview(&u).await });
                let url = url.to_owned();
                cx.spawn(async move |this, cx| {
                    if let Some(Ok(p)) = task.await {
                        if p.title.is_some() || p.description.is_some() {
                            let _ = this.update(cx, |this, cx| {
                                this.previews.insert(url, Some(p));
                                cx.notify();
                            });
                        }
                    }
                })
                .detach();
                None
            }
        }
    }

    fn render_preview(&self, url: &str, p: &UrlPreview, room: &RoomKey, cx: &mut Context<Self>) -> AnyElement {
        let image = p.image.as_deref().and_then(|i| self.avatars.update(cx, |a, cx| a.get(room.account, Some(i), cx)));
        let link = url.to_owned();
        div()
            .id(SharedString::from(format!("preview-{url}")))
            .max_w(px(420.))
            .rounded(px(16.))
            .bg(c(SURFACE_HIER))
            .overflow_hidden()
            .flex()
            .cursor_pointer()
            .on_click(move |_, _, cx| cx.open_url(&link))
            .when_some(image, |d, i| d.child(img(i).w(px(88.)).h(px(88.)).flex_none()))
            .child(
                div()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w(px(0.))
                    .when_some(p.site.clone(), |d, s| {
                        d.child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelSmall).child(s))
                    })
                    .when_some(p.title.clone(), |d, t| d.child(typo(div(), TypeRole::TitleSmall).child(t)))
                    .when_some(p.description.clone(), |d, t| {
                        d.child(
                            typo(div().text_color(c(ON_VAR)).max_h(px(54.)).overflow_hidden(), TypeRole::BodySmall)
                                .child(t),
                        )
                    }),
            )
            .into_any_element()
    }

    /// A poll: each answer with its votes; click to vote while it is open.
    pub(super) fn render_poll(
        &mut self,
        start_id: String,
        result: accord_core::matrix_sdk_ui::timeline::PollResult,
        own: bool,
        room: &RoomKey,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let me = self.sources.iter().find(|s| s.key == *room).map(|s| s.own_user.clone()).unwrap_or_default();
        let total: usize = result.votes.values().map(Vec::len).sum();
        let ended = result.end_time.is_some();
        let src = self.sources.iter().position(|s| s.key == *room).unwrap_or(0);
        let mut col = div()
            .w(px(320.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(typo(div(), TypeRole::TitleMedium).child(result.question.clone()));
        for a in &result.answers {
            let voters = result.votes.get(&a.id).map(Vec::as_slice).unwrap_or(&[]);
            let mine = voters.iter().any(|u| u.as_str() == me);
            let share = if total == 0 { 0. } else { voters.len() as f32 / total as f32 };
            let (sid, aid) = (start_id.clone(), a.id.clone());
            col = col.child(
                div()
                    .id(SharedString::from(format!("poll-{start_id}-{}", a.id)))
                    .relative()
                    .h(px(40.))
                    .rounded(px(12.))
                    .bg(c(SURFACE_HIER))
                    .overflow_hidden()
                    .when(!ended, |d| d.cursor_pointer())
                    .when(mine, |d| d.border_2().border_color(c(PRIMARY)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if ended {
                            return;
                        }
                        if let Some(tl) = this.sources[src].timeline.clone() {
                            let (sid, aid) = (sid.clone(), aid.clone());
                            this.rt.spawn(async move {
                                let _ = tl.vote(&sid, vec![aid]).await;
                            });
                        }
                        cx.notify();
                    }))
                    .child(div().absolute().top_0().bottom_0().left_0().w(gpui::relative(share)).bg(c(if mine {
                        ColorRole::PRIMARY_CONTAINER
                    } else {
                        ColorRole::SECONDARY_CONTAINER
                    })))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(typo(div(), TypeRole::BodyMedium).child(a.text.clone()))
                            .child(
                                typo(div().text_color(c(ON_VAR)), TypeRole::LabelMedium)
                                    .child(voters.len().to_string()),
                            ),
                    ),
            );
        }
        let footer =
            format!("{total} vote{}{}", if total == 1 { "" } else { "s" }, if ended { " · Ended" } else { "" });
        col = col.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall).child(footer))
                .when(self.can_end_poll(own) && !ended, |d| {
                    let sid = start_id.clone();
                    d.child(
                        gpui_kit_material::prelude::MaterialButton::new(SharedString::from(format!("end-{start_id}")))
                            .variant(gpui_kit_material::prelude::ButtonVariant::Text)
                            .child(tr("End poll"))
                            .on_click(cx.listener(move |this, _, _, cx| this.end_poll(src, sid.clone(), cx))),
                    )
                }),
        );
        col.into_any_element()
    }

    /// Scroll so the message with `event_id` is in view (if it is loaded). Returns whether it was.
    pub(super) fn jump_to_event(&mut self, event_id: &str, cx: &mut Context<Self>) -> bool {
        let ix = self.rows.iter().position(|r| match r {
            Row::Event { item, .. } => {
                item.as_event().and_then(|e| e.event_id()).is_some_and(|e| e.as_str() == event_id)
            }
            _ => false,
        });
        match ix {
            Some(ix) => {
                self.list.scroll_to_reveal_item(ix);
                self.flash = Some(event_id.to_owned());
                cx.notify();
                true
            }
            None => false,
        }
    }

    /// Scroll to the "New" marker.
    pub(super) fn jump_to_unread(&mut self, cx: &mut Context<Self>) {
        if let Some(ix) = self.rows.iter().position(|r| matches!(r, Row::NewMarker)) {
            self.list.scroll_to_reveal_item(ix);
            cx.notify();
        }
    }

    /// Who has read up to this message (others only), for the receipts under it.
    pub(super) fn receipts(&self, ev: &EventTimelineItem, src: usize) -> Vec<String> {
        let own = &self.sources[src].own_user;
        ev.read_receipts().keys().map(|u| u.to_string()).filter(|u| u != own).collect()
    }

    /// The little row of read-receipt avatars under a message.
    pub(super) fn render_receipts(&self, users: &[String], key: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        if users.is_empty() || !crate::prefs::Prefs::get(cx).show_receipts {
            return None;
        }
        let shown: Vec<&String> = users.iter().take(4).collect();
        let more = users.len().saturating_sub(shown.len());
        let names: Vec<String> = users
            .iter()
            .map(|u| {
                self.members.iter().find(|m| m.user_id == *u).map(|m| m.name().to_owned()).unwrap_or_else(|| u.clone())
            })
            .collect();
        let mut row = div().flex().items_center().gap(px(2.));
        for u in shown {
            let member = self.members.iter().find(|m| m.user_id == *u);
            let name = member.map(|m| m.name().to_owned()).unwrap_or_else(|| u.clone());
            let image = member
                .and_then(|m| m.avatar_url.clone())
                .and_then(|url| self.avatars.update(cx, |a, cx| a.get(self.summary.key.account, Some(&url), cx)));
            row = row.child(crate::avatars::avatar_or_image(image, u, &name, 16.));
        }
        if more > 0 {
            row = row.child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelSmall).child(format!("+{more}")));
        }
        Some(
            gpui_kit_material::prelude::MaterialTooltip::plain(
                SharedString::from(format!("rr-{key}")),
                format!("Read by {}", names.join(", ")),
            )
            .trigger(row.id(SharedString::from(format!("rr-row-{key}"))))
            .into_any_element(),
        )
    }

    /// A Beeper message request: accept (the chat joins your inbox) or delete. Replying accepts too.
    pub(super) fn render_request_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let b = self.summary.bridge.as_ref().filter(|b| b.message_request)?;
        let key = self.summary.key.clone();
        let (k1, k2) = (key.clone(), key);
        use gpui_kit_material::prelude::{ButtonVariant, MaterialButton};
        Some(
            enter(
                div()
                    .mx(px(12.))
                    .mb(px(6.))
                    .px(px(16.))
                    .py(px(12.))
                    .rounded(px(20.))
                    .bg(c(SURFACE_HI))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(icon("mark_email_unread", 22., PRIMARY))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                typo(div(), TypeRole::TitleSmall)
                                    .child(format!("Message request on {}", b.network_name)),
                            )
                            .child(
                                typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall)
                                    .child(tr("They won't know you've seen it until you accept or reply.")),
                            ),
                    )
                    .child(MaterialButton::new("req-delete").variant(ButtonVariant::Text).child(tr("Delete")).on_click(
                        cx.listener(move |this, _, _, cx| {
                            let (mgr, k) = (this.mgr.clone(), k1.clone());
                            let tx = this.notice_tx.clone();
                            this.rt.spawn(async move {
                                let res = match mgr.account(&k.account) {
                                    Ok(a) => a.delete_message_request(&k.room).await,
                                    Err(e) => Err(e),
                                };
                                if let Err(e) = res {
                                    let _ = tx.unbounded_send(format!("Couldn't delete it: {e}"));
                                }
                            });
                            cx.notify();
                        }),
                    ))
                    .child(
                        MaterialButton::new("req-accept").variant(ButtonVariant::Filled).child(tr("Accept")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                let (mgr, k) = (this.mgr.clone(), k2.clone());
                                let tx = this.notice_tx.clone();
                                this.rt.spawn(async move {
                                    let res = match mgr.account(&k.account) {
                                        Ok(a) => a.accept_message_request(&k.room).await,
                                        Err(e) => Err(e),
                                    };
                                    if let Err(e) = res {
                                        let _ = tx.unbounded_send(format!("Couldn't accept it: {e}"));
                                    }
                                });
                                cx.notify();
                            }),
                        ),
                    ),
                "request-banner",
                4.,
            )
            .into_any_element(),
        )
    }

    /// "Alice's identity changed" above the composer, with a button to accept it.
    pub(super) fn render_identity_warning(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let w = self.identity_warnings.first()?.clone();
        let more = self.identity_warnings.len() - 1;
        let text = if w.was_verified {
            format!(
                "{}'s verified identity changed. Make sure it's really them before sharing anything private.",
                w.name
            )
        } else {
            format!("{}'s identity changed. This can happen when they set up a new device or reset encryption.", w.name)
        };
        let text = if more > 0 { format!("{text} ({more} more)") } else { text };
        let (key, user) = (self.summary.key.clone(), w.user_id.clone());
        Some(
            enter(
                div()
                    .mx(px(12.))
                    .mb(px(6.))
                    .px(px(16.))
                    .py(px(10.))
                    .rounded(px(16.))
                    .bg(c(if w.was_verified { DANGER_CONT } else { SURFACE_HI }))
                    .text_color(c(if w.was_verified { ON_DANGER_CONT } else { ON }))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(icon(
                        if w.was_verified { "gpp_maybe" } else { "info" },
                        20.,
                        if w.was_verified { ON_DANGER_CONT } else { ON_VAR },
                    ))
                    .child(typo(div().flex_1().min_w(px(0.)), TypeRole::BodyMedium).child(text))
                    .child(
                        gpui_kit_material::prelude::MaterialButton::new(SharedString::from(format!(
                            "idw-{}",
                            w.user_id
                        )))
                        .variant(gpui_kit_material::prelude::ButtonVariant::Tonal)
                        .child(if w.was_verified { "Withdraw verification" } else { "OK" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let (mgr, key, user) = (this.mgr.clone(), key.clone(), user.clone());
                            this.identity_warnings.retain(|x| x.user_id != user);
                            this.rt.spawn(async move {
                                if let Ok(a) = mgr.account(&key.account) {
                                    let _ = a.acknowledge_identity(&user).await;
                                }
                            });
                            cx.notify();
                        })),
                    ),
                SharedString::from(format!("idw-{}", w.user_id)),
                4.,
            )
            .into_any_element(),
        )
    }

    /// "Alice and Bob are typing…" above the composer.
    pub(super) fn render_typing(&self) -> Option<AnyElement> {
        let names = &self.typing;
        if names.is_empty() {
            return None;
        }
        let text = match names.as_slice() {
            [a] => format!("{a} is typing…"),
            [a, b] => format!("{a} and {b} are typing…"),
            [a, b, rest @ ..] => format!("{a}, {b} and {} others are typing…", rest.len()),
            [] => return None,
        };
        Some(
            enter(
                typo(div().mx(px(16.)).mb(px(4.)).text_color(c(ON_VAR)), TypeRole::BodySmall).child(text),
                "typing",
                4.,
            )
            .into_any_element(),
        )
    }

    /// The newest pinned message, as a banner under the header (click to jump to it).
    pub(super) fn render_pinned(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.pinned.last()?.clone();
        let text = self
            .rows
            .iter()
            .find_map(|r| match r {
                Row::Event { item, .. } => item
                    .as_event()
                    .filter(|e| e.event_id().is_some_and(|i| i.as_str() == id))
                    .and_then(|e| e.content().as_message().map(|m| m.body().to_owned())),
                _ => None,
            })
            .unwrap_or_else(|| "Pinned message".into());
        let count = self.pinned.len();
        Some(
            div()
                .id("pinned-banner")
                .accessible(gpui::Role::Button, "Pinned messages")
                .mx(px(12.))
                .mt(px(6.))
                .px(px(14.))
                .py(px(8.))
                .rounded(px(16.))
                .bg(c(SURFACE_HI))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if count > 1 {
                        this.pinned_open = true;
                        cx.notify();
                    } else if !this.jump_to_event(&id, cx) {
                        this.composer_notice = Some("That message is further back than what is loaded.".into());
                        cx.notify();
                    }
                }))
                .child(icon("push_pin", 18., PRIMARY))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .child(typo(div().text_color(c(PRIMARY)), TypeRole::LabelMedium).child(if count > 1 {
                            format!("Pinned message · {count}")
                        } else {
                            "Pinned message".into()
                        }))
                        .child(typo(div().truncate(), TypeRole::BodyMedium).child(text)),
                )
                .into_any_element(),
        )
    }

    /// Moderators: "N people want to join" under the header; click to review them in Room info.
    pub(super) fn render_join_requests(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self.knock_count;
        if n == 0 || self.thread_root.is_some() {
            return None;
        }
        let key = self.sources[0].key.clone();
        Some(
            div()
                .id("join-requests-banner")
                .accessible(gpui::Role::Button, "Review join requests")
                .mx(px(12.))
                .mt(px(6.))
                .px(px(14.))
                .py(px(8.))
                .rounded(px(16.))
                .bg(c(ColorRole::SECONDARY_CONTAINER))
                .text_color(c(ColorRole::ON_SECONDARY_CONTAINER))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(ChatEvent::OpenJoinRequests(key.clone()))))
                .child(icon("person_add", 18., ColorRole::ON_SECONDARY_CONTAINER))
                .child(typo(div().flex_1().min_w(px(0.)).truncate(), TypeRole::BodyMedium).child(if n == 1 {
                    "1 person wants to join".to_owned()
                } else {
                    format!("{n} people want to join")
                }))
                .child(typo(div(), TypeRole::LabelLarge).child(tr("Review")))
                .into_any_element(),
        )
    }

    /// Full-size image viewer over the conversation; click or Escape closes it.
    pub(super) fn render_lightbox(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (image, name, source, room) = self.lightbox.clone()?;
        let (zoom, (pan_x, pan_y), swipe) = (self.lightbox_zoom, self.lightbox_pan, self.lightbox_swipe);
        // Swiping down (unzoomed) fades the viewer out as it follows the finger.
        let fade = (1. - swipe.abs() / 400.).clamp(0.3, 1.);
        // The picture fills a clipped box; zooming enlarges it around the centre, then pans.
        let inset = -(zoom - 1.) / 2.;
        let picture = div().relative().w_full().h(gpui::relative(0.85)).overflow_hidden().child(
            img(image)
                .absolute()
                .w(gpui::relative(zoom))
                .h(gpui::relative(zoom))
                .left(gpui::relative(inset))
                .top(gpui::relative(inset))
                .ml(px(pan_x))
                .mt(px(pan_y + swipe))
                .object_fit(gpui::ObjectFit::Contain),
        );
        Some(
            enter_overlay(
                div()
                    .id("lightbox")
                    .absolute()
                    .inset_0()
                    .bg(gpui::black().opacity(0.87 * fade))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.))
                    .p(px(24.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.lightbox_zoom > 1.01 {
                            // Zoomed in: a tap goes back to fitting the screen first.
                            this.lightbox_zoom = 1.;
                            this.lightbox_pan = (0., 0.);
                        } else {
                            this.lightbox = None;
                        }
                        cx.notify();
                    }))
                    // Pinch (two fingers, or a trackpad) zooms between 1× and 5×.
                    .on_pinch(cx.listener(|this, e: &gpui::PinchEvent, _, cx| {
                        this.lightbox_zoom = (this.lightbox_zoom * (1. + e.delta)).clamp(1., 5.);
                        if this.lightbox_zoom <= 1.01 {
                            this.lightbox_pan = (0., 0.);
                        }
                        this.lightbox_swipe = 0.;
                        cx.notify();
                    }))
                    // Dragging pans a zoomed picture; unzoomed, a long enough swipe down (or up)
                    // closes the viewer.
                    .on_scroll(cx.listener(|this, e: &gpui::ScrollEvent, _, cx| {
                        let d = e.delta.pixel_delta(px(20.));
                        let (dx, dy) = (f32::from(d.x), f32::from(d.y));
                        if this.lightbox_zoom > 1.01 {
                            let limit = 600. * (this.lightbox_zoom - 1.);
                            this.lightbox_pan = (
                                (this.lightbox_pan.0 + dx).clamp(-limit, limit),
                                (this.lightbox_pan.1 + dy).clamp(-limit, limit),
                            );
                        } else {
                            this.lightbox_swipe += dy;
                            if matches!(e.touch_phase, gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled) {
                                if this.lightbox_swipe.abs() > 140. {
                                    this.lightbox = None;
                                }
                                this.lightbox_swipe = 0.;
                            } else if this.lightbox_swipe.abs() > 260. {
                                this.lightbox = None;
                                this.lightbox_swipe = 0.;
                            }
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(picture)
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                gpui_kit_material::prelude::MaterialButton::new("lightbox-save")
                                    .variant(gpui_kit_material::prelude::ButtonVariant::Tonal)
                                    .icon(sym("download"))
                                    .child(tr("Save"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.save_file(name.clone(), source.clone(), room.clone());
                                        cx.stop_propagation();
                                    })),
                            )
                            .child(
                                gpui_kit_material::prelude::MaterialButton::new("lightbox-close")
                                    .variant(gpui_kit_material::prelude::ButtonVariant::Text)
                                    .child(tr("Close"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.lightbox = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
                "lightbox",
                0.,
            )
            .into_any_element(),
        )
    }

    /// A one-line description of a state event (joins, renames, …), or None to hide it.
    pub(super) fn state_text(ev: &EventTimelineItem) -> Option<(&'static str, String)> {
        use accord_core::matrix_sdk_ui::timeline::{
            AnyOtherStateEventContentChange as S, MembershipChange as M, TimelineItemContent as C,
        };
        let who = match ev.sender_profile() {
            accord_core::matrix_sdk_ui::timeline::TimelineDetails::Ready(p) => {
                p.display_name.clone().unwrap_or_else(|| ev.sender().to_string())
            }
            _ => ev.sender().to_string(),
        };
        Some(match ev.content() {
            C::MembershipChange(m) => {
                let target = m.display_name().unwrap_or_else(|| m.user_id().localpart().to_owned());
                match m.change()? {
                    M::Joined | M::InvitationAccepted => ("login", format!("{target} joined")),
                    M::Left => ("logout", format!("{target} left")),
                    M::Invited => ("person_add", format!("{who} invited {target}")),
                    M::Kicked => ("person_remove", format!("{who} removed {target}")),
                    M::Banned | M::KickedAndBanned => ("block", format!("{who} banned {target}")),
                    M::Unbanned => ("lock_open", format!("{who} unbanned {target}")),
                    M::InvitationRejected => ("close", format!("{target} declined the invite")),
                    M::InvitationRevoked => ("close", format!("{who} withdrew {target}'s invite")),
                    M::Knocked => ("front_hand", format!("{target} asked to join")),
                    _ => return None,
                }
            }
            C::ProfileChange(p) => match (p.displayname_change(), p.avatar_url_change()) {
                (Some(c), _) => match (&c.old, &c.new) {
                    (Some(o), Some(n)) => ("badge", format!("{o} is now {n}")),
                    (None, Some(n)) => ("badge", format!("{} set their name to {n}", p.user_id())),
                    _ => ("badge", format!("{who} removed their name")),
                },
                (None, Some(_)) => ("account_circle", format!("{who} changed their picture")),
                _ => return None,
            },
            C::OtherState(o) => match o.content() {
                S::RoomName(_) => ("edit", format!("{who} renamed the room")),
                S::RoomTopic(_) => ("subject", format!("{who} changed the topic")),
                S::RoomAvatar(_) => ("image", format!("{who} changed the room picture")),
                S::RoomEncryption(_) => ("lock", "Messages here are end-to-end encrypted".into()),
                S::RoomCreate(_) => ("celebration", format!("{who} created the room")),
                S::RoomPinnedEvents(_) => ("push_pin", format!("{who} changed the pinned messages")),
                S::RoomJoinRules(_) => ("key", format!("{who} changed who can join")),
                S::RoomHistoryVisibility(_) => ("history", format!("{who} changed who can read history")),
                S::RoomPowerLevels(_) => ("shield_person", format!("{who} changed permissions")),
                S::RoomCanonicalAlias(_) => ("alternate_email", format!("{who} changed the room's address")),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// A run of state events: the first line, and "and N more" that expands.
    pub(super) fn render_states(
        &mut self,
        ix: usize,
        items: &[std::sync::Arc<accord_core::matrix_sdk_ui::timeline::TimelineItem>],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lines: Vec<(&'static str, String)> =
            items.iter().filter_map(|i| i.as_event().and_then(Self::state_text)).collect();
        let key = format!(
            "states-{ix}-{}",
            items.first().and_then(|i| i.as_event()).map(super::item_key).unwrap_or_default()
        );
        let expanded = self.expanded_states.contains(&key);
        let shown: Vec<&(&str, String)> =
            if expanded { lines.iter().collect() } else { lines.iter().take(1).collect() };
        let more = lines.len().saturating_sub(1);
        let k2 = key.clone();
        div()
            .w_full()
            .px(px(24.))
            .py(px(4.))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(2.))
            .children(shown.into_iter().map(|(ic, t)| {
                typo(div().flex().items_center().gap(px(6.)).text_color(c(ON_VAR)), TypeRole::BodySmall)
                    .child(icon(ic, 14., ON_VAR))
                    .child(t.clone())
            }))
            .when(more > 0, |d| {
                d.child(
                    typo(
                        div().id(SharedString::from(key.clone())).text_color(c(PRIMARY)).cursor_pointer().on_click(
                            cx.listener(move |this, _, _, cx| {
                                if !this.expanded_states.remove(&k2) {
                                    this.expanded_states.insert(k2.clone());
                                }
                                cx.notify();
                            }),
                        ),
                        TypeRole::LabelMedium,
                    )
                    .child(if expanded {
                        "Show less".to_owned()
                    } else {
                        format!("and {more} more")
                    }),
                )
            })
            .into_any_element()
    }
}

impl ChatView {
    /// "View source" dialog with the event's JSON.
    pub(super) fn render_source(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let json = self.source_view.clone()?;
        let copy = json.clone();
        Some(
            gpui_kit_material::prelude::MaterialDialog::new("view-source")
                .modal(true)
                .width(640.)
                .headline(tr("Event source"))
                .content(
                    div()
                        .id("source-scroll")
                        .mx(px(24.))
                        .max_h(px(480.))
                        .overflow_y_scroll()
                        .p(px(12.))
                        .rounded(px(12.))
                        .bg(c(SURFACE_HIER))
                        .font_family(crate::theme::mono_font(cx))
                        .text_size(px(12.))
                        .child(json),
                )
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.source_view = None;
                            cx.notify();
                        });
                    }
                })
                .action(
                    gpui_kit_material::prelude::MaterialButton::new("source-copy")
                        .variant(gpui_kit_material::prelude::ButtonVariant::Text)
                        .child(tr("Copy"))
                        .on_click(move |_, _, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))),
                )
                .action(
                    gpui_kit_material::prelude::MaterialButton::new("source-close")
                        .variant(gpui_kit_material::prelude::ButtonVariant::Filled)
                        .child(tr("Close"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.source_view = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn open_search(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx));
        cx.subscribe(&field, |this: &mut Self, _, ev: &gpui_kit::component::input::InputEvent, cx| {
            if let gpui_kit::component::input::InputEvent::PressEnter { .. } = ev {
                this.run_search(cx);
            }
        })
        .detach();
        let f = field.clone();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(60)).await;
            let _ = cx.update(|window, cx| f.update(cx, |s, cx| s.focus(window, cx)));
        })
        .detach();
        self.search = Some((field, Vec::new(), false));
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some((field, _, _)) = &self.search else { return };
        let term = field.read(cx).value().trim().to_owned();
        if term.is_empty() {
            return;
        }
        if let Some(s) = &mut self.search {
            s.2 = true;
        }
        let (mgr, key, encrypted) = (self.mgr.clone(), self.sources[0].key.clone(), self.summary.is_encrypted);
        // Encrypted rooms are searched here (the server can't read them); others on the server,
        // falling back to here if the server can't.
        let task = on_backend(&self.rt, async move {
            let a = mgr.account(&key.account)?;
            if encrypted {
                return a.search_local(&key.room, &term).await;
            }
            match a.search_messages(&key.room, &term).await {
                Ok(hits) => Ok(hits),
                Err(_) => a.search_local(&key.room, &term).await,
            }
        });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(s) = &mut this.search {
                    s.2 = false;
                    match res {
                        Some(Ok(hits)) => s.1 = hits,
                        Some(Err(e)) => this.composer_notice = Some(format!("Search failed: {e}")),
                        None => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Message search dialog (on the server, or on this device for encrypted rooms).
    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (field, hits, loading) = self.search.as_ref()?;
        let n = hits.len();
        let mut list = div().id("search-results").max_h(px(420.)).overflow_y_scroll().flex().flex_col().gap(px(2.));
        for (i, h) in hits.iter().enumerate() {
            let id = h.event_id.clone();
            let who = self
                .members
                .iter()
                .find(|m| m.user_id == h.sender)
                .map(|m| m.name().to_owned())
                .unwrap_or(h.sender.clone());
            let when = chrono::DateTime::from_timestamp_millis(h.timestamp_ms as i64)
                .map(|d| d.with_timezone(&chrono::Local).format("%e %b %Y, %H:%M").to_string())
                .unwrap_or_default();
            list = list.child(
                gpui_kit_material::prelude::ListItem::new(SharedString::from(format!("hit-{i}")), h.body.clone())
                    .supporting(format!("{who} · {when}"))
                    .density(gpui_kit_material::prelude::ListDensity::Compact)
                    .segment(gpui_kit_material::tokens::shape::list_corners(i, n))
                    .container(SURFACE_HI)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.search = None;
                        if !this.jump_to_event(&id, cx) {
                            this.composer_notice = Some("That message is further back than what is loaded.".into());
                        }
                        cx.notify();
                    })),
            );
        }
        let encrypted = self.summary.is_encrypted;
        Some(
            gpui_kit_material::prelude::MaterialDialog::new("message-search")
                .modal(true)
                .width(560.)
                .headline(tr("Search messages"))
                .content(
                    div()
                        .px(px(24.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(
                            gpui_kit_material::prelude::TextField::new("search-field", field)
                                .outlined()
                                .label(tr("Search, then press Enter"))
                                .w_full(),
                        )
                        .when(encrypted, |d| {
                            d.child(
                                typo(div().text_color(c(ON_VAR)), TypeRole::BodySmall)
                                    .child(tr("Encrypted: searched on this device, through recent history (about the last thousand messages).")),
                            )
                        })
                        .when(*loading, |d| {
                            d.child(gpui_kit_material::prelude::LoadingIndicator::new("search-loading", "Searching"))
                        })
                        .child(list),
                )
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.search = None;
                            cx.notify();
                        });
                    }
                })
                .into_any_element(),
        )
    }
}

impl ChatView {
    /// Save the loaded history as HTML or JSON (sender, time, text; media as file names).
    pub(super) fn export_chat(&mut self, html: bool, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let mut items = Vec::new();
        for r in &self.rows {
            let Row::Event { item, .. } = r else { continue };
            let Some(e) = item.as_event() else { continue };
            let who = match e.sender_profile() {
                accord_core::matrix_sdk_ui::timeline::TimelineDetails::Ready(p) => {
                    p.display_name.clone().unwrap_or_else(|| e.sender().to_string())
                }
                _ => e.sender().to_string(),
            };
            let ts = u64::from(e.timestamp().0);
            let when = chrono::DateTime::from_timestamp_millis(ts as i64)
                .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default();
            let body = if e.content().is_redacted() {
                "(deleted)".to_owned()
            } else {
                e.content().as_message().map(|m| m.body().to_owned()).unwrap_or_else(|| "(not a text message)".into())
            };
            items.push((who, e.sender().to_string(), ts, when, body));
        }
        let name: String = self.summary.name.chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
        let out = if html {
            let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let rows: String = items
                .iter()
                .map(|(who, _, _, when, body)| {
                    format!(
                        "<div class=m><b>{}</b> <span>{}</span><p>{}</p></div>\n",
                        esc(who),
                        esc(when),
                        esc(body).replace('\n', "<br>")
                    )
                })
                .collect();
            format!(
                "<!doctype html><meta charset=utf-8><title>{t}</title><style>body{{font-family:sans-serif;max-width:760px;margin:2em auto}}.m{{margin:.8em 0}}span{{color:#888;font-size:.85em}}p{{margin:.2em 0}}</style><h1>{t}</h1>\n{rows}",
                t = esc(&self.summary.name)
            )
        } else {
            let v: Vec<serde_json::Value> = items
                .iter()
                .map(|(who, id, ts, _, body)| serde_json::json!({ "sender": id, "name": who, "ts": ts, "body": body }))
                .collect();
            serde_json::to_string_pretty(&serde_json::json!({ "room": self.summary.name, "messages": v }))
                .unwrap_or_default()
        };
        let dir = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(ToOwned::to_owned))
            .unwrap_or_else(std::env::temp_dir);
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("{name}.{}", if html { "html" } else { "json" })));
        let n = items.len();
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let ok = std::fs::write(&path, out).is_ok();
                let _ = this.update(cx, |this, cx| {
                    this.composer_notice = Some(if ok {
                        format!("Exported {n} messages (the loaded history). Scroll up first to include older ones.")
                    } else {
                        "Couldn't write the file.".into()
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The text of a loaded message, by event ID.
    fn loaded_text(&self, event_id: &str) -> Option<(String, String)> {
        self.rows.iter().find_map(|r| match r {
            Row::Event { item, .. } => {
                item.as_event().filter(|e| e.event_id().is_some_and(|i| i.as_str() == event_id)).map(|e| {
                    let who = match e.sender_profile() {
                        accord_core::matrix_sdk_ui::timeline::TimelineDetails::Ready(p) => {
                            p.display_name.clone().unwrap_or_else(|| e.sender().to_string())
                        }
                        _ => e.sender().to_string(),
                    };
                    (who, e.content().as_message().map(|m| m.body().to_owned()).unwrap_or_else(|| "Message".into()))
                })
            }
            _ => None,
        })
    }

    /// All pinned messages, newest first; click one to jump to it.
    pub(super) fn render_pinned_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.pinned_open {
            return None;
        }
        use gpui_kit_material::prelude::*;
        let n = self.pinned.len();
        let mut list = div().id("pinned-list").max_h(px(420.)).overflow_y_scroll().flex().flex_col().gap(px(2.));
        for (i, id) in self.pinned.iter().rev().enumerate() {
            let (who, text) =
                self.loaded_text(id).unwrap_or_else(|| ("Not loaded yet".into(), "Scroll up to load it".into()));
            let id2 = id.clone();
            list = list.child(
                ListItem::new(SharedString::from(format!("pin-{i}")), text)
                    .supporting(who)
                    .leading(ListLeading::Icon(sym("push_pin")))
                    .density(ListDensity::Compact)
                    .segment(gpui_kit_material::tokens::shape::list_corners(i, n))
                    .container(SURFACE_HI)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pinned_open = false;
                        if !this.jump_to_event(&id2, cx) {
                            this.composer_notice = Some("That message is further back than what is loaded.".into());
                        }
                        cx.notify();
                    })),
            );
        }
        Some(
            MaterialDialog::new("pinned-dialog")
                .modal(true)
                .width(520.)
                .headline(format!("Pinned messages · {n}"))
                .content(div().px(px(24.)).child(list))
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.pinned_open = false;
                            cx.notify();
                        });
                    }
                })
                .into_any_element(),
        )
    }

    /// Images and files in the loaded history; click to open or save.
    pub(super) fn render_files(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.files_open {
            return None;
        }
        use accord_core::matrix_sdk::ruma::events::room::message::MessageType;
        use gpui_kit_material::prelude::*;
        let mut entries: Vec<(
            String,
            String,
            accord_core::matrix_sdk::ruma::events::room::MediaSource,
            RoomKey,
            &'static str,
        )> = Vec::new();
        for r in self.rows.iter().rev() {
            let Row::Event { src, item } = r else { continue };
            let Some(e) = item.as_event() else { continue };
            let Some(m) = e.content().as_message() else { continue };
            let when = chrono::DateTime::from_timestamp_millis(u64::from(e.timestamp().0) as i64)
                .map(|d| d.with_timezone(&chrono::Local).format("%e %b %Y").to_string())
                .unwrap_or_default();
            let room = self.sources[*src].key.clone();
            match m.msgtype() {
                MessageType::Image(i) => {
                    entries.push((i.filename.clone().unwrap_or(i.body.clone()), when, i.source.clone(), room, "image"))
                }
                MessageType::Video(v) => {
                    entries.push((v.filename.clone().unwrap_or(v.body.clone()), when, v.source.clone(), room, "movie"))
                }
                MessageType::Audio(a) => entries.push((
                    a.filename.clone().unwrap_or(a.body.clone()),
                    when,
                    a.source.clone(),
                    room,
                    "music_note",
                )),
                MessageType::File(f) => entries.push((
                    f.filename.clone().unwrap_or(f.body.clone()),
                    when,
                    f.source.clone(),
                    room,
                    "description",
                )),
                _ => {}
            }
        }
        let n = entries.len();
        let mut list = div().id("files-list").max_h(px(460.)).overflow_y_scroll().flex().flex_col().gap(px(2.));
        for (i, (name, when, source, room, ic)) in entries.into_iter().enumerate() {
            let label = name.clone();
            list = list.child(
                ListItem::new(SharedString::from(format!("file-row-{i}")), label)
                    .supporting(when)
                    .leading(ListLeading::Icon(sym(ic)))
                    .trailing(ListTrailing::Icon(sym("download")))
                    .density(ListDensity::Compact)
                    .segment(gpui_kit_material::tokens::shape::list_corners(i, n))
                    .container(SURFACE_HI)
                    .on_click(
                        cx.listener(move |this, _, _, _| this.save_file(name.clone(), source.clone(), room.clone())),
                    ),
            );
        }
        Some(
            MaterialDialog::new("files-dialog")
                .modal(true)
                .width(520.)
                .headline(tr("Shared files"))
                .supporting_text(if n == 0 {
                    "No files in the loaded history. Scroll up to load older messages."
                } else {
                    "From the loaded history. Click one to save and open it."
                })
                .content(div().px(px(24.)).child(list))
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.files_open = false;
                            cx.notify();
                        });
                    }
                })
                .into_any_element(),
        )
    }
}

impl ChatView {
    /// Polls in the loaded history, split into Active and Ended; click one to jump to it.
    pub(super) fn render_poll_history(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let show_ended = self.poll_history?;
        use gpui_kit_material::prelude::*;
        let mut all: Vec<(usize, accord_core::PollSummary)> = Vec::new();
        for (ix, s) in self.sources.iter().enumerate() {
            all.extend(accord_core::RoomTimeline::polls(s.items.iter()).into_iter().map(|p| (ix, p)));
        }
        all.sort_by_key(|p| std::cmp::Reverse(p.1.timestamp));
        let (active, ended): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, p)| !p.ended);
        let (n_active, n_ended) = (active.len(), ended.len());
        let shown = if show_ended { ended } else { active };
        let n = shown.len();
        let this = cx.entity().downgrade();
        let tabs = ConnectedButtonGroup::new("poll-history-tabs", "Poll history")
            .options([
                ("active", SharedString::from(format!("Active ({n_active})"))),
                ("ended", SharedString::from(format!("Ended ({n_ended})"))),
            ])
            .selected(if show_ended { "ended" } else { "active" })
            .full_width()
            .on_change(move |v, _, cx| {
                let ended = v.as_ref() == "ended";
                let _ = this.update(cx, |this, cx| {
                    this.poll_history = Some(ended);
                    cx.notify();
                });
            });
        let mut list = div().id("poll-history-list").max_h(px(420.)).overflow_y_scroll().flex().flex_col().gap(px(2.));
        for (i, (_, p)) in shown.into_iter().enumerate() {
            let when = chrono::DateTime::from_timestamp_millis(p.timestamp as i64)
                .map(|d| d.with_timezone(&chrono::Local).format("%e %b %Y").to_string())
                .unwrap_or_default();
            let votes = format!("{when} · {} vote{}", p.votes, if p.votes == 1 { "" } else { "s" });
            let eid = p.event_id.clone();
            let item = ListItem::new(SharedString::from(format!("poll-row-{i}")), p.question.clone())
                .supporting(votes)
                .leading(ListLeading::Icon(sym(if p.ended { "how_to_vote" } else { "ballot" })))
                .density(ListDensity::Compact)
                .segment(gpui_kit_material::tokens::shape::list_corners(i, n))
                .container(SURFACE_HI)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.poll_history = None;
                    if !this.jump_to_event(&eid, cx) {
                        this.composer_notice = Some("That poll is further back than what is loaded.".into());
                    }
                    cx.notify();
                }));
            list = list.child(item);
        }
        let empty = if show_ended { "No ended polls in the loaded history." } else { "No active polls in the loaded history." };
        let load_more = MaterialButton::new("poll-history-more")
            .variant(ButtonVariant::Text)
            .child(tr("Load older messages"))
            .on_click(cx.listener(|this, _, _, cx| {
                for s in &this.sources {
                    if let Some(tl) = s.timeline.clone() {
                        this.rt.spawn(async move {
                            let _ = tl.paginate_back(200).await;
                        });
                    }
                }
                cx.notify();
            }));
        Some(
            MaterialDialog::new("poll-history-dialog")
                .modal(true)
                .width(520.)
                .headline(tr("Poll history"))
                .content(
                    div()
                        .px(px(24.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(tabs)
                        .when(n == 0, |d| d.child(typo(div().text_color(c(ON_VAR)), TypeRole::BodyMedium).child(empty)))
                        .child(list)
                        .child(load_more),
                )
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.poll_history = None;
                            cx.notify();
                        });
                    }
                })
                .into_any_element(),
        )
    }
}

/// The document viewer: what is open and what it shows.
pub(super) struct DocView {
    name: String,
    source: accord_core::matrix_sdk::ruma::events::room::MediaSource,
    room: RoomKey,
    state: DocState,
}

enum DocState {
    Loading,
    Pages(Vec<std::sync::Arc<gpui::RenderImage>>),
    Blocks(Vec<crate::richtext::Block>),
    Error(String),
}

impl ChatView {
    /// Download a document and show it: PDF pages, Markdown, or text / code.
    pub(super) fn open_doc(
        &mut self,
        name: String,
        source: accord_core::matrix_sdk::ruma::events::room::MediaSource,
        room: RoomKey,
        kind: crate::viewer::DocKind,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer::DocKind;
        self.doc = Some(DocView { name, source: source.clone(), room: room.clone(), state: DocState::Loading });
        let mgr = self.mgr.clone();
        // Pages are decoded off the UI thread; the images are made on it.
        enum Loaded {
            Pages(Vec<crate::viewer::Page>),
            Blocks(Vec<crate::richtext::Block>),
        }
        let task = on_backend(&self.rt, async move {
            let bytes = mgr.account(&room.account).map_err(|e| e.to_string())?.media_source(source, None).await.map_err(|e| e.to_string())?;
            tokio::task::spawn_blocking(move || -> Result<Loaded, String> {
                match kind {
                    DocKind::Pdf => crate::viewer::render_pdf(bytes, 1.5).map(Loaded::Pages),
                    DocKind::Markdown => {
                        let text = crate::viewer::text_of(&bytes)?;
                        // The same Markdown → HTML as sending a message, then our rich text.
                        let content = accord_core::matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_markdown(&text);
                        let html = match content.msgtype {
                            accord_core::matrix_sdk::ruma::events::room::message::MessageType::Text(t) => {
                                t.formatted.map(|f| f.body)
                            }
                            _ => None,
                        };
                        Ok(Loaded::Blocks(match html {
                            Some(h) => crate::richtext::parse_html(&h),
                            None => crate::richtext::parse_plain(&text),
                        }))
                    }
                    DocKind::Text { lang } => {
                        let text = crate::viewer::text_of(&bytes)?;
                        Ok(Loaded::Blocks(vec![crate::richtext::Block::Code(text, lang)]))
                    }
                }
            })
            .await
            .map_err(|e| e.to_string())?
        });
        cx.spawn(async move |this, cx| {
            let res = task.await.unwrap_or_else(|| Err("cancelled".into()));
            let _ = this.update(cx, |this, cx| {
                let Some(doc) = this.doc.as_mut() else { return };
                doc.state = match res {
                    Ok(Loaded::Pages(pages)) => DocState::Pages(
                        pages
                            .into_iter()
                            .filter_map(|p| image::RgbaImage::from_raw(p.width, p.height, p.bgra))
                            .map(|buf| std::sync::Arc::new(gpui::RenderImage::new(smallvec::smallvec![image::Frame::new(buf)])))
                            .collect(),
                    ),
                    Ok(Loaded::Blocks(b)) => DocState::Blocks(b),
                    Err(e) => DocState::Error(e),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn close_doc(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if let Some(DocView { state: DocState::Pages(pages), .. }) = self.doc.take() {
            for p in pages {
                let _ = window.drop_image(p);
            }
        }
        cx.notify();
    }

    pub(super) fn render_doc(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit_material::prelude::*;
        let doc = self.doc.as_ref()?;
        let (name, source, room) = (doc.name.clone(), doc.source.clone(), doc.room.clone());
        let body: AnyElement = match &doc.state {
            DocState::Loading => div()
                .flex()
                .justify_center()
                .p(px(32.))
                .child(LoadingIndicator::new("doc-loading", "Loading"))
                .into_any_element(),
            DocState::Error(e) => {
                typo(div().p(px(24.)).text_color(c(ON_VAR)), TypeRole::BodyLarge).child(e.clone()).into_any_element()
            }
            DocState::Pages(pages) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .p(px(12.))
                .children(pages.iter().map(|p| {
                    gpui::img(gpui::ImageSource::Render(p.clone())).w_full().max_w(px(900.)).object_fit(gpui::ObjectFit::Contain)
                }))
                .into_any_element(),
            DocState::Blocks(blocks) => {
                let ctx = self.text_ctx("doc-viewer", cx);
                div().p(px(16.)).child(crate::richtext::render(blocks, &ctx, window, cx)).into_any_element()
            }
        };
        Some(
            crate::theme::enter_overlay(
            div()
                .id("doc-viewer")
                .absolute()
                .inset_0()
                .occlude()
                .bg(c(ColorRole::SURFACE))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(56.))
                        .flex_none()
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .bg(c(ColorRole::SURFACE_CONTAINER_LOW))
                        .child(
                            IconButton::new("doc-close", sym("close"), "Close")
                                .on_click(cx.listener(|this, _, window, cx| this.close_doc(window, cx))),
                        )
                        .child(typo(div().flex_1().min_w(px(0.)).truncate(), TypeRole::TitleMedium).child(name.clone()))
                        .child(
                            IconButton::new("doc-save", sym("download"), "Save").on_click(cx.listener(move |this, _, _, _| {
                                this.save_file(name.clone(), source.clone(), room.clone())
                            })),
                        ),
                )
                .child(div().id("doc-scroll").flex_1().min_h(px(0.)).overflow_y_scroll().child(body)),
                "doc-viewer-in",
                16.,
            )
            .into_any_element(),
        )
    }
}

/// What the image viewer shows: the picture, its file name, where to download it, its room.
pub(super) type Lightbox =
    (std::sync::Arc<gpui::Image>, String, accord_core::matrix_sdk::ruma::events::room::MediaSource, RoomKey);
