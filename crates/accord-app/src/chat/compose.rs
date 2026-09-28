//! The composer's behaviour: drafts, typing notifications, slash commands, attachments
//! (picker, drag and drop, pasted images), autocomplete for `@people`, `#rooms` and `:emoji:`,
//! and the emoji picker.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use accord_core::RoomKey;
use gpui::{div, prelude::*, px, Context, SharedString, Window};
use gpui_kit_material::tokens::typography::TypeRole;

use super::ChatView;
use crate::theme::*;

/// Unsent text per room, kept while the app runs.
static DRAFTS: LazyLock<Mutex<HashMap<RoomKey, String>>> = LazyLock::new(Default::default);
/// Recently used emoji, newest first.
static RECENT_EMOJI: LazyLock<Mutex<Vec<String>>> = LazyLock::new(Default::default);

pub(super) fn take_draft(key: &RoomKey) -> Option<String> {
    DRAFTS.lock().ok()?.get(key).cloned()
}

fn save_draft(key: &RoomKey, text: &str) {
    if let Ok(mut d) = DRAFTS.lock() {
        if text.trim().is_empty() {
            d.remove(key);
        } else {
            d.insert(key.clone(), text.to_owned());
        }
    }
}

pub(super) fn note_emoji_used(e: &str) {
    if let Ok(mut r) = RECENT_EMOJI.lock() {
        r.retain(|x| x != e);
        r.insert(0, e.to_owned());
        r.truncate(24);
    }
}

pub(super) fn recent_emoji() -> Vec<String> {
    RECENT_EMOJI.lock().map(|r| r.clone()).unwrap_or_default()
}

/// One autocomplete suggestion.
#[derive(Clone)]
pub(super) struct Suggestion {
    pub label: String,
    pub detail: String,
    /// Shown before the label (an emoji, or empty).
    pub glyph: String,
    /// Replaces the token being typed.
    pub insert: String,
}

/// Where a picked emoji goes.
#[derive(Clone)]
pub(super) enum EmojiTarget {
    Composer,
    /// React to a message (source index, timeline item).
    Reaction(usize, Box<accord_core::matrix_sdk_ui::timeline::EventTimelineItem>),
}

/// Emoji groups in picker order, with their tab icons and names.
pub(super) const GROUPS: [(emojis::Group, &str, &str); 9] = [
    (emojis::Group::SmileysAndEmotion, "mood", "Smileys"),
    (emojis::Group::PeopleAndBody, "waving_hand", "People"),
    (emojis::Group::AnimalsAndNature, "pets", "Nature"),
    (emojis::Group::FoodAndDrink, "restaurant", "Food"),
    (emojis::Group::TravelAndPlaces, "flight", "Travel"),
    (emojis::Group::Activities, "sports_soccer", "Activities"),
    (emojis::Group::Objects, "lightbulb", "Objects"),
    (emojis::Group::Symbols, "emoji_symbols", "Symbols"),
    (emojis::Group::Flags, "flag", "Flags"),
];

/// Emoji matching `query` (by name or shortcode), or a whole group when the query is empty.
pub(super) fn emoji_matches(query: &str, group: emojis::Group, tone: emojis::SkinTone) -> Vec<String> {
    let q = query.trim().to_lowercase();
    let with_tone = |e: &'static emojis::Emoji| e.with_skin_tone(tone).unwrap_or(e).as_str().to_owned();
    if q.is_empty() {
        group.emojis().filter(|e| e.skin_tone().is_none_or(|t| t == emojis::SkinTone::Default)).map(with_tone).collect()
    } else {
        emojis::iter()
            .filter(|e| e.skin_tone().is_none_or(|t| t == emojis::SkinTone::Default))
            .filter(|e| e.name().contains(&q) || e.shortcodes().any(|s| s.contains(&q)))
            .take(120)
            .map(with_tone)
            .collect()
    }
}

/// The word being typed at the end of `text`, if it starts with `@`, `#` or `:`.
fn trailing_token(text: &str) -> Option<&str> {
    let start = text.rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
    let tok = &text[start..];
    (tok.len() >= 2 && tok.starts_with(['@', '#', ':'])).then_some(tok)
}

impl ChatView {
    /// The composer's text changed: keep the draft, tell the room we are typing, and refresh
    /// autocomplete.
    pub(super) fn on_text_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        save_draft(&self.summary.key, &text);
        if crate::prefs::Prefs::get(cx).send_typing {
            self.update_typing(!text.trim().is_empty());
        }
        self.update_suggestions(&text, cx);
        cx.notify();
    }

    /// Typing notifications: start (refreshed every 4 s while typing), stop when emptied or sent.
    pub(super) fn update_typing(&mut self, typing: bool) {
        let now = Instant::now();
        let due = match (typing, self.typing_sent) {
            (true, Some(t)) => now.duration_since(t) > Duration::from_secs(4),
            (true, None) => true,
            (false, Some(_)) => true,
            (false, None) => false,
        };
        if !due {
            return;
        }
        self.typing_sent = typing.then_some(now);
        let key = self.sources[self.send_target()].key.clone();
        let mgr = self.mgr.clone();
        self.rt.spawn(async move {
            if let Ok(a) = mgr.account(&key.account) {
                let _ = a.set_typing(&key.room, typing).await;
            }
        });
    }

    fn update_suggestions(&mut self, text: &str, cx: &mut Context<Self>) {
        self.suggest_sel = 0;
        let Some(tok) = trailing_token(text) else {
            self.suggestions.clear();
            return;
        };
        let q = tok[1..].to_lowercase();
        self.suggestions = match tok.as_bytes()[0] {
            b'@' => {
                let mut out: Vec<Suggestion> = self
                    .members
                    .iter()
                    .filter(|m| m.name().to_lowercase().contains(&q) || m.user_id.to_lowercase().contains(&q))
                    .take(6)
                    .map(|m| Suggestion {
                        label: m.name().to_owned(),
                        detail: m.user_id.clone(),
                        glyph: String::new(),
                        insert: format!("[{}](https://matrix.to/#/{}) ", m.name(), m.user_id),
                    })
                    .collect();
                if "room".starts_with(&q) {
                    out.push(Suggestion {
                        label: "@room".into(),
                        detail: "Notify everyone in the room".into(),
                        glyph: String::new(),
                        insert: "@room ".into(),
                    });
                }
                out
            }
            b'#' => self
                .mgr
                .inbox()
                .snapshot(&accord_core::InboxFilter {
                    query: Some(q.clone()),
                    accounts: Some(vec![self.summary.key.account]),
                    ..Default::default()
                })
                .into_iter()
                .filter_map(|r| r.canonical_alias.clone().map(|a| (r, a)))
                .take(6)
                .map(|(r, alias)| Suggestion {
                    label: r.name.clone(),
                    detail: alias.clone(),
                    glyph: String::new(),
                    insert: format!("[{alias}](https://matrix.to/#/{alias}) "),
                })
                .collect(),
            _ => emojis::iter()
                .filter(|e| e.shortcodes().any(|s| s.starts_with(&q)))
                .take(8)
                .map(|e| Suggestion {
                    label: format!(":{}:", e.shortcode().unwrap_or_default()),
                    detail: e.name().to_owned(),
                    glyph: e.as_str().to_owned(),
                    insert: format!("{} ", e.as_str()),
                })
                .collect(),
        };
        let _ = cx;
    }

    /// Replace the token being typed with suggestion `ix`.
    pub(super) fn accept_suggestion(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.suggestions.get(ix).cloned() else { return };
        let text = self.input.read(cx).value().to_string();
        let Some(tok) = trailing_token(&text) else { return };
        let new = format!("{}{}", &text[..text.len() - tok.len()], s.insert);
        if !s.glyph.is_empty() {
            note_emoji_used(&s.glyph);
        }
        self.suggestions.clear();
        self.input.update(cx, |st, cx| {
            st.set_value(new, window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    /// Slash commands. Returns true when `text` was a command (handled or rejected).
    pub(super) fn run_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(rest) = text.strip_prefix('/') else { return false };
        if rest.starts_with('/') {
            return false; // "//" sends a literal slash
        }
        let (cmd, arg) = match rest.split_once(char::is_whitespace) {
            Some((c, a)) => (c.to_lowercase(), a.trim().to_owned()),
            None => (rest.to_lowercase(), String::new()),
        };
        let key = self.sources[self.send_target()].key.clone();
        let timeline = self.sources[self.send_target()].timeline.clone();
        let mgr = self.mgr.clone();
        let say = |text: String| {
            let tl = timeline.clone();
            async move {
                match tl {
                    Some(tl) => tl.send_text(&text).await,
                    None => Ok(()),
                }
            }
        };
        let notice = |this: &mut Self, msg: &str| {
            this.composer_notice = Some(msg.to_owned());
        };
        let fut: futures::future::BoxFuture<'static, accord_core::Result<()>> = match cmd.as_str() {
            "me" if !arg.is_empty() => {
                let tl = timeline.clone();
                Box::pin(async move {
                    match tl {
                        Some(tl) => tl.send_emote(&arg).await,
                        None => Ok(()),
                    }
                })
            }
            "shrug" => Box::pin(say(format!("{arg} ¯\\\\\\_(ツ)\\_/¯").trim().to_owned())),
            "tableflip" => Box::pin(say(format!("{arg} (╯°□°)╯︵ ┻━┻").trim().to_owned())),
            "unflip" => Box::pin(say(format!("{arg} ┬──┬ ノ( ゜-゜ノ)").trim().to_owned())),
            "lenny" => Box::pin(say(format!("{arg} ( ͡° ͜ʖ ͡°)").trim().to_owned())),
            "plain" if !arg.is_empty() => {
                // Escape Markdown so the text goes out exactly as typed.
                let escaped: String = arg
                    .chars()
                    .flat_map(|ch| {
                        let esc = matches!(ch, '*' | '_' | '`' | '[' | ']' | '#' | '>' | '~' | '\\');
                        esc.then_some('\\').into_iter().chain(std::iter::once(ch))
                    })
                    .collect();
                Box::pin(say(escaped))
            }
            "join" if !arg.is_empty() => Box::pin(async move {
                let a = mgr.account(&key.account)?;
                let (room, via) = match accord_core::parse_matrix_link(&arg) {
                    Some(l) if l.room().is_some() => (l.room().unwrap_or_default().to_owned(), l.via().to_vec()),
                    _ => (arg.clone(), Vec::new()),
                };
                let via: Vec<&str> = via.iter().map(String::as_str).collect();
                a.join(&room, &via).await.map(|_| ())
            }),
            "invite" if arg.starts_with('@') => {
                Box::pin(async move { mgr.account(&key.account)?.invite(&key.room, &arg).await })
            }
            "nick" if !arg.is_empty() => {
                Box::pin(async move { mgr.account(&key.account)?.set_display_name(Some(&arg)).await })
            }
            "topic" => Box::pin(async move { mgr.account(&key.account)?.set_room_topic(&key.room, &arg).await }),
            "roomname" if !arg.is_empty() => {
                Box::pin(async move { mgr.account(&key.account)?.set_room_name(&key.room, &arg).await })
            }
            "leave" => Box::pin(async move { mgr.account(&key.account)?.leave(&key.room).await }),
            "ignore" if arg.starts_with('@') => {
                Box::pin(async move { mgr.account(&key.account)?.ignore_user(&arg).await })
            }
            "unignore" if arg.starts_with('@') => {
                Box::pin(async move { mgr.account(&key.account)?.unignore_user(&arg).await })
            }
            "help" => {
                notice(
                    self,
                    "Commands: /me, /shrug, /tableflip, /unflip, /lenny, /plain, /join, /invite, /nick, /topic, \
                     /roomname, /leave, /ignore, /unignore. Start with // to send a slash.",
                );
                self.input.update(cx, |s, cx| s.set_value("", window, cx));
                cx.notify();
                return true;
            }
            _ => {
                notice(self, &format!("Unknown command /{cmd}. Type /help for the list."));
                cx.notify();
                return true;
            }
        };
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        save_draft(&self.summary.key, "");
        self.composer_notice = None;
        let (tx, name) = (self.notice_tx.clone(), cmd.clone());
        self.rt.spawn(async move {
            if let Err(e) = fut.await {
                let _ = tx.unbounded_send(format!("/{name} failed: {e}"));
            }
        });
        cx.notify();
        true
    }

    /// Clear the composer after sending (draft too, typing stops).
    pub(super) fn after_send(&mut self) {
        save_draft(&self.summary.key, "");
        self.suggestions.clear();
        self.composer_notice = None;
        self.update_typing(false);
    }

    /// Open the system file picker and send what is chosen.
    pub(super) fn pick_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Send".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| this.send_files(paths, cx));
            }
        })
        .detach();
    }

    /// Upload and send files to the room (one message each), showing them while they upload.
    pub(super) fn send_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let src = self.send_target();
        let Some(tl) = self.sources[src].timeline.clone() else { return };
        for path in paths {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.uploads.push(name.clone());
            let tl = tl.clone();
            let task = crate::bridge::on_backend(&self.rt, async move { tl.send_file(&path, None).await });
            cx.spawn(async move |this, cx| {
                let res = task.await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(i) = this.uploads.iter().position(|n| *n == name) {
                        this.uploads.remove(i);
                    }
                    if let Some(Err(e)) = res {
                        this.composer_notice = Some(format!("Couldn't send {name}: {e}"));
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Ctrl+V with an image on the clipboard: send it as a picture.
    pub(super) fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else { return false };
        let Some(image) = item.entries().iter().find_map(|e| match e {
            gpui::ClipboardEntry::Image(i) => Some(i.clone()),
            _ => None,
        }) else {
            return false;
        };
        let ext = match image.format {
            gpui::ImageFormat::Png => "png",
            gpui::ImageFormat::Jpeg => "jpg",
            gpui::ImageFormat::Gif => "gif",
            gpui::ImageFormat::Webp => "webp",
            _ => "png",
        };
        let path = std::env::temp_dir().join(format!(
            "accord-paste-{}.{ext}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
        ));
        if std::fs::write(&path, &image.bytes).is_err() {
            return false;
        }
        self.send_files(vec![path], cx);
        true
    }

    /// The autocomplete popup above the composer.
    pub(super) fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.suggestions.is_empty() {
            return None;
        }
        let mut list =
            div().mx(px(12.)).mb(px(6.)).p(px(4.)).rounded(px(20.)).bg(c(SURFACE_HIER)).flex().flex_col().gap(px(2.));
        for (i, s) in self.suggestions.iter().enumerate() {
            let selected = i == self.suggest_sel;
            list = list.child(
                div()
                    .id(SharedString::from(format!("suggest-{i}")))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(c(SELECTED)))
                    .hover(|d| d.bg(c(SELECTED)))
                    .on_click(cx.listener(move |this, _, window, cx| this.accept_suggestion(i, window, cx)))
                    .when(!s.glyph.is_empty(), |d| d.child(div().text_size(px(20.)).child(s.glyph.clone())))
                    .child(typo(div(), TypeRole::BodyLarge).child(s.label.clone()))
                    .child(typo(div().truncate().text_color(c(ON_VAR)), TypeRole::BodySmall).child(s.detail.clone())),
            );
        }
        Some(enter(list, "suggestions", 6.))
    }

    /// Open the emoji picker for the composer or for reacting to a message.
    pub(super) fn open_emoji(&mut self, target: EmojiTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.emoji_open = Some(target);
        let q = self.emoji_query.clone();
        q.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn pick_emoji(&mut self, e: String, window: &mut Window, cx: &mut Context<Self>) {
        note_emoji_used(&e);
        match self.emoji_open.take() {
            Some(EmojiTarget::Composer) => self.input.update(cx, |s, cx| {
                s.insert(e, window, cx);
                s.focus(window, cx);
            }),
            Some(EmojiTarget::Reaction(src, item)) => self.toggle_reaction(src, &item, &e),
            None => {}
        }
        cx.notify();
    }

    /// The emoji picker: search, recently used, the nine groups and a skin-tone choice.
    pub(super) fn render_emoji_picker(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.emoji_open.as_ref()?;
        let query = self.emoji_query.read(cx).value().to_string();
        let (group, _, group_name) = GROUPS[self.emoji_group];
        let mut sections: Vec<(String, Vec<String>)> = Vec::new();
        if query.trim().is_empty() {
            let recent = recent_emoji();
            if !recent.is_empty() {
                sections.push(("Recently used".into(), recent));
            }
            sections.push((group_name.into(), emoji_matches("", group, self.emoji_tone)));
        } else {
            sections.push(("Results".into(), emoji_matches(&query, group, self.emoji_tone)));
        }
        let mut grid = div().id("emoji-grid").flex_1().min_h(px(0.)).overflow_y_scroll().flex().flex_col().gap(px(8.));
        for (title, list) in sections {
            grid = grid.child(typo(div().px(px(4.)).text_color(c(ON_VAR)), TypeRole::LabelMedium).child(title));
            let mut cells = div().flex().flex_wrap();
            for e in list {
                let pick = e.clone();
                cells = cells.child(
                    div()
                        .id(SharedString::from(format!("emoji-{e}")))
                        .size(px(40.))
                        .rounded(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(24.))
                        .cursor_pointer()
                        .hover(|d| d.bg(c(SELECTED)))
                        .on_click(cx.listener(move |this, _, window, cx| this.pick_emoji(pick.clone(), window, cx)))
                        .child(e),
                );
            }
            grid = grid.child(cells);
        }
        let mut tabs = div().flex().gap(px(2.));
        for (i, (_, ic, name)) in GROUPS.iter().enumerate() {
            let selected = i == self.emoji_group;
            tabs = tabs.child(
                gpui_kit_material::prelude::MaterialTooltip::plain(SharedString::from(format!("etab-tip-{i}")), *name)
                    .trigger(
                        div()
                            .id(SharedString::from(format!("etab-{i}")))
                            .size(px(36.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(selected, |d| d.bg(c(ColorRole::SECONDARY_CONTAINER)))
                            .hover(|d| d.bg(c(SELECTED)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.emoji_group = i;
                                this.emoji_query.update(cx, |s, cx| s.set_value("", window, cx));
                                cx.notify();
                            }))
                            .child(icon(ic, 20., if selected { ColorRole::ON_SECONDARY_CONTAINER } else { ON_VAR })),
                    ),
            );
        }
        // Skin tone: cycles through the six Unicode tones.
        const TONES: [(emojis::SkinTone, &str); 6] = [
            (emojis::SkinTone::Default, "👋"),
            (emojis::SkinTone::Light, "👋🏻"),
            (emojis::SkinTone::MediumLight, "👋🏼"),
            (emojis::SkinTone::Medium, "👋🏽"),
            (emojis::SkinTone::MediumDark, "👋🏾"),
            (emojis::SkinTone::Dark, "👋🏿"),
        ];
        let tone_ix = TONES.iter().position(|(t, _)| *t == self.emoji_tone).unwrap_or(0);
        let tone = div()
            .id("emoji-tone")
            .size(px(36.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(20.))
            .cursor_pointer()
            .hover(|d| d.bg(c(SELECTED)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.emoji_tone = TONES[(tone_ix + 1) % TONES.len()].0;
                cx.notify();
            }))
            .child(TONES[tone_ix].1);
        let panel = div()
            .absolute()
            .bottom(px(64.))
            .right(px(16.))
            .w(px(376.))
            .h(px(420.))
            .p(px(12.))
            .rounded(px(28.))
            .bg(c(ColorRole::SURFACE_CONTAINER))
            .shadow(gpui_kit_material::tokens::elevation::level3())
            .flex()
            .flex_col()
            .gap(px(8.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.emoji_open = None;
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.emoji_open = None;
                    this.input.update(cx, |s, cx| s.focus(window, cx));
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div().flex_1().child(
                            gpui_kit_material::prelude::TextField::new("emoji-search", &self.emoji_query)
                                .label("Search emoji")
                                .w_full(),
                        ),
                    )
                    .child(tone),
            )
            .child(tabs)
            .child(grid);
        Some(enter_overlay(panel, "emoji-picker", 12.))
    }
}
