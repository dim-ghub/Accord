//! The conversation pane: header, live timeline, composer.

use std::sync::Arc;

use accord_core::{
    matrix_sdk_ui::timeline::{TimelineDetails, TimelineItem, VirtualTimelineItem},
    AccountManager, RoomKey, RoomSummary, RoomTimeline,
};
use eyeball_im::{Vector, VectorDiff};
use futures::{channel::mpsc, StreamExt};
use gpui::{
    div, list, prelude::*, px, AnyElement, Context, Entity, FontWeight, ListAlignment, ListState, SharedString,
    Subscription, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use tokio::runtime::Handle;

use crate::theme::*;

enum TimelineMsg {
    Ready(RoomTimeline),
    Reset(Vector<Arc<TimelineItem>>),
    Diffs(Vec<VectorDiff<Arc<TimelineItem>>>),
    Error(String),
}

pub struct ChatView {
    mgr: Arc<AccountManager>,
    rt: Handle,
    pub key: RoomKey,
    summary: RoomSummary,
    account_label: SharedString,
    account_color: u32,
    items: Vector<Arc<TimelineItem>>,
    list: ListState,
    input: Entity<InputState>,
    timeline: Option<RoomTimeline>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        mgr: Arc<AccountManager>,
        rt: Handle,
        summary: RoomSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = summary.key.clone();
        let (account_label, account_color) = mgr
            .account(&key.account)
            .map(|a| {
                let m = a.meta();
                (SharedString::from(m.label), m.color & 0xFFFFFF)
            })
            .unwrap_or_default();
        let placeholder = match &summary.bridge {
            Some(b) => format!("Message {} ({} via {})", summary.name, b.network_name, account_label),
            None if summary.is_dm => format!("Message @{}", summary.name),
            None => format!("Message #{}", summary.name),
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { secondary: false, shift: false } = ev {
                this.send(window, cx);
            }
        });

        let (tx, mut rx) = mpsc::unbounded::<TimelineMsg>();
        {
            let mgr = mgr.clone();
            let key = key.clone();
            rt.spawn(async move {
                let run = async {
                    let account = mgr.account(&key.account)?;
                    let tl = account.timeline(&key.room).await?;
                    let _ = tx.unbounded_send(TimelineMsg::Ready(tl.clone()));
                    let (items, stream) = tl.subscribe().await;
                    let _ = tx.unbounded_send(TimelineMsg::Reset(items));
                    let _ = account.mark_room_read(&key.room).await;
                    let tl2 = tl.clone();
                    tokio::spawn(async move {
                        let _ = tl2.paginate_back(50).await;
                    });
                    futures::pin_mut!(stream);
                    while let Some(diffs) = stream.next().await {
                        if tx.unbounded_send(TimelineMsg::Diffs(diffs)).is_err() {
                            break;
                        }
                    }
                    Ok::<_, accord_core::Error>(())
                };
                if let Err(e) = run.await {
                    let _ = tx.unbounded_send(TimelineMsg::Error(e.to_string()));
                }
            });
        }
        cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let alive = this.update(cx, |this, cx| {
                    match msg {
                        TimelineMsg::Ready(tl) => this.timeline = Some(tl),
                        TimelineMsg::Reset(items) => this.items = items,
                        TimelineMsg::Diffs(diffs) => {
                            for d in diffs {
                                d.apply(&mut this.items);
                            }
                        }
                        TimelineMsg::Error(e) => this.error = Some(e),
                    }
                    this.list.reset(this.items.len());
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            mgr,
            rt,
            key,
            summary,
            account_label,
            account_color,
            items: Vector::new(),
            list: ListState::new(0, ListAlignment::Bottom, px(600.)),
            input,
            timeline: None,
            error: None,
            _subs: vec![sub],
        }
    }

    pub fn set_summary(&mut self, summary: RoomSummary) {
        self.summary = summary;
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let Some(tl) = self.timeline.clone() else { return };
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        let mgr = self.mgr.clone();
        let key = self.key.clone();
        self.rt.spawn(async move {
            if let Err(e) = tl.send_text(&text).await {
                tracing::warn!("send failed: {e}");
            }
            if let Ok(a) = mgr.account(&key.account) {
                let _ = a.mark_room_read(&key.room).await;
            }
        });
    }

    fn render_item(&mut self, ix: usize, _window: &mut Window, _cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.items.get(ix).cloned() else { return div().into_any_element() };
        if let Some(v) = item.as_virtual() {
            return match v {
                VirtualTimelineItem::DateDivider(ts) => {
                    let date = chrono::DateTime::from_timestamp_millis(i64::from(ts.0))
                        .map(|d| d.with_timezone(&chrono::Local).format("%A, %e %B").to_string())
                        .unwrap_or_default();
                    divider(date, ON_MUTED).into_any_element()
                }
                VirtualTimelineItem::ReadMarker => divider("New".into(), DANGER).into_any_element(),
                _ => div().into_any_element(),
            };
        }
        let Some(ev) = item.as_event() else { return div().into_any_element() };
        let content = ev.content();
        let (body, italic) = if let Some(m) = content.as_message() {
            (m.body().to_owned(), false)
        } else if content.is_unable_to_decrypt() {
            ("🔒 Waiting for the key to decrypt this message".to_owned(), true)
        } else {
            // State events, membership changes, etc.: hide in this first version.
            return div().h(px(0.)).into_any_element();
        };
        let sender = ev.sender().to_string();
        let name = match ev.sender_profile() {
            TimelineDetails::Ready(p) => p.display_name.clone().unwrap_or_else(|| sender.clone()),
            _ => sender.clone(),
        };
        let ts = u64::from(ev.timestamp().0);
        let time = chrono::DateTime::from_timestamp_millis(ts as i64)
            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
            .unwrap_or_default();

        // Group consecutive messages from the same sender within 5 minutes (Discord style).
        let grouped = ix > 0
            && self
                .items
                .get(ix - 1)
                .and_then(|p| p.as_event().map(|p| (p.sender().to_string(), u64::from(p.timestamp().0))))
                .is_some_and(|(s, t)| s == sender && ts.saturating_sub(t) < 5 * 60_000);
        let (_, name_color) = avatar_colors(&sender);
        let text = div()
            .text_size(px(15.))
            .line_height(px(22.))
            .text_color(c(if italic { ON_VAR } else { ON }))
            .when(italic, |d| d.italic())
            .when(ev.is_local_echo(), |d| d.opacity(0.6))
            .child(body);

        if grouped {
            div()
                .flex()
                .gap(px(14.))
                .px(px(24.))
                .py(px(1.))
                .child(div().w(px(40.)).flex_none())
                .child(text)
                .into_any_element()
        } else {
            div()
                .flex()
                .gap(px(14.))
                .px(px(24.))
                .pt(px(12.))
                .pb(px(1.))
                .child(avatar(&sender, &name, 40.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w(px(0.))
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .items_end()
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(c(name_color))
                                        .child(name),
                                )
                                .child(div().text_size(px(12.)).text_color(c(ON_MUTED)).child(time)),
                        )
                        .child(text),
                )
                .into_any_element()
        }
    }
}

fn divider(label: String, color: u32) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(24.))
        .py(px(10.))
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .text_color(c(color))
        .child(div().flex_1().h(px(1.)).bg(c(if color == DANGER { DANGER } else { SELECTED })))
        .child(label)
        .child(div().flex_1().h(px(1.)).bg(c(if color == DANGER { DANGER } else { SELECTED })))
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = &self.summary;
        let mut subtitle: Vec<String> = Vec::new();
        if let Some(b) = &s.bridge {
            subtitle.push(b.network_name.clone());
        }
        subtitle.push(format!("via {}", self.account_label));
        if s.joined_members > 2 {
            subtitle.push(format!("{} members", s.joined_members));
        }
        if s.is_encrypted {
            subtitle.push("Encrypted".into());
        }
        let header = div()
            .h(px(64.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(24.))
            .border_b_1()
            .border_color(c(SURFACE_HIER))
            .child(if s.is_dm || s.bridge.is_some() {
                avatar(s.key.room.as_str(), &s.name, 36.)
            } else {
                div().text_size(px(22.)).text_color(c(ON_MUTED)).child("#")
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div().text_size(px(17.)).font_weight(FontWeight::EXTRA_BOLD).truncate().child(s.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .text_color(c(ON_VAR))
                            .child(div().size(px(8.)).rounded_full().bg(c(self.account_color)))
                            .child(subtitle.join(" · ")),
                    ),
            )
            .when_some(s.topic.clone(), |d, t| {
                d.child(div().max_w(px(360.)).text_size(px(13.)).text_color(c(ON_VAR)).truncate().child(t))
            });

        let body = if let Some(e) = &self.error {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c(DANGER))
                .child(e.clone())
                .into_any_element()
        } else {
            list(self.list.clone(), cx.processor(|this, ix, window, cx| this.render_item(ix, window, cx)))
                .flex_1()
                .pb(px(8.))
                .into_any_element()
        };

        let composer = div()
            .mx(px(16.))
            .mb(px(16.))
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(56.))
            .px(px(12.))
            .rounded(px(28.))
            .bg(c(SURFACE_HI))
            .child(icon("plus", 22., ON_VAR))
            .child(div().flex_1().child(Input::new(&self.input).appearance(false)))
            .child(
                div()
                    .size(px(44.))
                    .rounded(px(16.))
                    .bg(c(PRIMARY))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("send", 20., ON_PRIMARY)),
            );

        div().size_full().flex().flex_col().bg(c(BG)).child(header).child(body).child(composer)
    }
}
