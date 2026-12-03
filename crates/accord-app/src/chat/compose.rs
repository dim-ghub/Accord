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
/// Files waiting in the pre-send preview: each with its quarter turns (pictures only).
pub(super) struct Staged {
    pub items: Vec<StagedItem>,
    /// Send pictures smaller (at most 2048 px, JPEG).
    pub compress: bool,
}

pub(super) struct StagedItem {
    pub path: PathBuf,
    pub turns: u8,
}

/// Pictures the preview can rotate and shrink (not GIFs: they would lose their animation).
pub(super) fn is_still_image(path: &std::path::Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("jpg" | "jpeg" | "png" | "webp")
    )
}

/// Apply the preview's edits: rotate by `turns` quarter turns and, with `compress`, fit within
/// 2048 px and re-encode as JPEG. Returns the file to send (the original when unchanged).
pub(super) fn prepare_image(path: &std::path::Path, turns: u8, compress: bool) -> Result<PathBuf, String> {
    let turns = turns % 4;
    if (turns == 0 && !compress) || !is_still_image(path) {
        return Ok(path.to_owned());
    }
    let img = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let img = match turns {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("picture");
    let dir = std::env::temp_dir();
    if compress {
        let img = if img.width() > 2048 || img.height() > 2048 {
            img.resize(2048, 2048, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let out = dir.join(format!("{stem}-accord.jpg"));
        let mut file = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 85)
            .encode_image(&img.to_rgb8())
            .map_err(|e| e.to_string())?;
        Ok(out)
    } else {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
        let out = dir.join(format!("{stem}-accord.{ext}"));
        img.save(&out).map_err(|e| e.to_string())?;
        Ok(out)
    }
}

#[cfg(test)]
mod prepare_tests {
    use super::*;

    #[test]
    fn rotates_and_compresses() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("wide.png");
        image::RgbImage::from_pixel(40, 10, image::Rgb([200, 10, 10])).save(&src).unwrap();
        assert_eq!(prepare_image(&src, 0, false).unwrap(), src);
        let turned = prepare_image(&src, 1, false).unwrap();
        let t = image::open(&turned).unwrap();
        assert_eq!((t.width(), t.height()), (10, 40));
        let small = prepare_image(&src, 2, true).unwrap();
        assert_eq!(small.extension().and_then(|e| e.to_str()), Some("jpg"));
        assert_eq!(image::open(&small).unwrap().width(), 40);
        let txt = dir.path().join("notes.txt");
        std::fs::write(&txt, "x").unwrap();
        assert_eq!(prepare_image(&txt, 1, true).unwrap(), txt);
    }
}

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
    // A command name being typed: the whole composer is "/abc" (not "//", a literal slash).
    if text.starts_with('/') && !text.starts_with("//") && !text.contains(char::is_whitespace) {
        return Some(text);
    }
    // The last word (whitespace may be several bytes, e.g. a no-break space from a phone keyboard).
    let tok = text.rsplit(char::is_whitespace).next().unwrap_or(text);
    (tok.len() >= 2 && tok.starts_with(['@', '#', ':'])).then_some(tok)
}

/// Slash commands: name, arguments, what it does (autocomplete and /help).
pub(super) const COMMANDS: &[(&str, &str, &str)] = &[
    ("me", "<action>", "Send an action (emote)"),
    ("shrug", "[text]", "Append ¯\\_(ツ)_/¯"),
    ("tableflip", "[text]", "Append (╯°□°)╯︵ ┻━┻"),
    ("unflip", "[text]", "Append ┬──┬ ノ( ゜-゜ノ)"),
    ("lenny", "[text]", "Append ( ͡° ͜ʖ ͡°)"),
    ("spoiler", "<text>", "Send text hidden behind a spoiler"),
    ("plain", "<text>", "Send text without Markdown"),
    ("html", "<markup>", "Send raw HTML"),
    ("join", "<#alias or link>", "Join a room"),
    ("invite", "<@user>", "Invite someone to this room"),
    ("kick", "<@user> [reason]", "Remove someone from this room"),
    ("ban", "<@user> [reason]", "Ban someone from this room"),
    ("unban", "<@user>", "Lift a ban"),
    ("op", "<@user> [level]", "Set someone's power level (default 50)"),
    ("deop", "<@user>", "Reset someone's power level to 0"),
    ("topic", "[text]", "Set the room topic"),
    ("roomname", "<name>", "Set the room name"),
    ("nick", "<name>", "Set your display name"),
    ("myroomnick", "<name>", "Set your name in this room"),
    ("myroomavatar", "[reset]", "Set your picture in this room"),
    ("leave", "", "Leave this room"),
    ("ignore", "<@user>", "Hide someone's messages"),
    ("unignore", "<@user>", "Stop ignoring someone"),
    ("help", "", "List the commands"),
];

/// Commands whose name starts with `prefix` (without the slash).
pub(super) fn matching_commands(prefix: &str) -> impl Iterator<Item = &'static (&'static str, &'static str, &'static str)> {
    let prefix = prefix.to_lowercase();
    COMMANDS.iter().filter(move |(name, _, _)| name.starts_with(&prefix))
}

/// "@user:server rest of it" → the user ID and the (optional) rest.
pub(super) fn split_user_arg(arg: &str) -> Option<(String, Option<String>)> {
    let arg = arg.trim();
    let (user, rest) = match arg.split_once(char::is_whitespace) {
        Some((u, r)) => (u, Some(r.trim().to_owned()).filter(|r| !r.is_empty())),
        None => (arg, None),
    };
    (user.starts_with('@') && user.contains(':') && user.len() > 3).then(|| (user.to_owned(), rest))
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test]
    fn user_args() {
        assert_eq!(split_user_arg("@a:b.c"), Some(("@a:b.c".into(), None)));
        assert_eq!(split_user_arg("  @a:b.c   being rude "), Some(("@a:b.c".into(), Some("being rude".into()))));
        assert_eq!(split_user_arg("alice"), None);
        assert_eq!(split_user_arg(""), None);
    }

    #[test]
    fn command_tokens() {
        assert_eq!(trailing_token("/ki"), Some("/ki"));
        assert_eq!(trailing_token("//x"), None);
        assert_eq!(trailing_token("/kick @a"), Some("@a"));
        // Multi-byte whitespace before the token must not split a character.
        assert_eq!(trailing_token("hi\u{a0}@al"), Some("@al"));
        assert_eq!(trailing_token("hi\u{3000}#room"), Some("#room"));
        assert_eq!(trailing_token("hi\u{a0}"), None);
        assert_eq!(matching_commands("de").map(|c| c.0).collect::<Vec<_>>(), ["deop"]);
        assert!(matching_commands("").count() == COMMANDS.len());
    }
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
            b'/' => matching_commands(&q)
                .take(8)
                .map(|(name, args, what)| Suggestion {
                    label: if args.is_empty() { format!("/{name}") } else { format!("/{name} {args}") },
                    detail: (*what).to_owned(),
                    glyph: String::new(),
                    insert: format!("/{name} "),
                })
                .collect(),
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
            _ => {
                // The room's custom emoji first, then Unicode.
                let custom = self
                    .packs
                    .iter()
                    .flat_map(|p| p.emotes.iter().filter(|e| e.emoticon).map(move |e| (p, e)))
                    .filter(|(_, e)| e.shortcode.to_lowercase().starts_with(&q))
                    .take(4)
                    .map(|(p, e)| Suggestion {
                        label: format!(":{}:", e.shortcode),
                        detail: p.name.clone(),
                        glyph: String::new(),
                        insert: format!(":{}: ", e.shortcode),
                    });
                custom
                    .chain(emojis::iter().filter(|e| e.shortcodes().any(|s| s.starts_with(&q))).take(8).map(|e| {
                        Suggestion {
                            label: format!(":{}:", e.shortcode().unwrap_or_default()),
                            detail: e.name().to_owned(),
                            glyph: e.as_str().to_owned(),
                            insert: format!("{} ", e.as_str()),
                        }
                    }))
                    .take(8)
                    .collect()
            }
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
                // Exactly as typed: no Markdown at all.
                let tl = timeline.clone();
                Box::pin(async move {
                    match tl {
                        Some(tl) => tl.send_plain(&arg).await,
                        None => Ok(()),
                    }
                })
            }
            "html" if !arg.is_empty() => {
                let tl = timeline.clone();
                Box::pin(async move {
                    match tl {
                        Some(tl) => tl.send_html(&arg, &accord_core::html_to_plain(&arg)).await,
                        None => Ok(()),
                    }
                })
            }
            "spoiler" if !arg.is_empty() => {
                let tl = timeline.clone();
                Box::pin(async move {
                    match tl {
                        Some(tl) => tl.send_spoiler(&arg).await,
                        None => Ok(()),
                    }
                })
            }
            "kick" | "ban" | "unban" | "op" | "deop" => {
                let Some((user, rest)) = split_user_arg(&arg) else {
                    let usage = COMMANDS.iter().find(|c| c.0 == cmd).map(|c| c.1).unwrap_or("<@user>");
                    notice(self, &format!("Usage: /{cmd} {usage}"));
                    cx.notify();
                    return true;
                };
                match cmd.as_str() {
                    "kick" => Box::pin(async move {
                        mgr.account(&key.account)?.kick(&key.room, &user, rest.as_deref()).await
                    }),
                    "ban" => Box::pin(async move {
                        mgr.account(&key.account)?.ban(&key.room, &user, rest.as_deref()).await
                    }),
                    "unban" => Box::pin(async move { mgr.account(&key.account)?.unban(&key.room, &user).await }),
                    "deop" => {
                        Box::pin(async move { mgr.account(&key.account)?.set_power_level(&key.room, &user, 0).await })
                    }
                    _ => {
                        let level = match rest.as_deref().map(str::parse::<i64>) {
                            None => 50,
                            Some(Ok(l)) => l,
                            Some(Err(_)) => {
                                notice(self, "Usage: /op <@user> [level], where level is a number like 50 or 100");
                                cx.notify();
                                return true;
                            }
                        };
                        Box::pin(async move {
                            mgr.account(&key.account)?.set_power_level(&key.room, &user, level).await
                        })
                    }
                }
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
            "myroomnick" if !arg.is_empty() => {
                Box::pin(async move { mgr.account(&key.account)?.set_room_nick(&key.room, &arg).await })
            }
            "myroomavatar" => {
                // Pick a picture (or, with "reset", go back to your usual one).
                if arg == "reset" {
                    Box::pin(async move { mgr.account(&key.account)?.set_room_avatar_for_me(&key.room, None).await })
                } else {
                    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Use in this room".into()),
                    });
                    let rt = self.rt.clone();
                    cx.spawn(async move |this, cx| {
                        let Ok(Ok(Some(mut paths))) = rx.await else { return };
                        let Some(path) = paths.pop() else { return };
                        let task = crate::bridge::on_backend(&rt, async move {
                            mgr.account(&key.account)?.set_room_avatar_for_me(&key.room, Some(&path)).await
                        });
                        let res = task.await;
                        let _ = this.update(cx, |this, cx| {
                            this.composer_notice = Some(match res {
                                Some(Ok(())) => "Your picture in this room changed.".into(),
                                Some(Err(e)) => format!("Couldn't change it: {e}"),
                                None => "Couldn't change it.".into(),
                            });
                            cx.notify();
                        });
                    })
                    .detach();
                    self.input.update(cx, |s, cx| s.set_value("", window, cx));
                    save_draft(&self.summary.key, "");
                    return true;
                }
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
                let list: Vec<String> = COMMANDS.iter().map(|(n, _, _)| format!("/{n}")).collect();
                notice(self, &format!("Commands: {}. Start with // to send a slash.", list.join(", ")));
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

    /// Wrap the selection (or the cursor) in Markdown: `**bold**`, `_italic_`, and so on; line
    /// formats (quote, lists) prefix each selected line.
    pub(super) fn apply_format(&mut self, f: Format, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| {
            let text = s.value().to_string();
            let range = s.selected_range();
            let range = range.start.min(text.len())..range.end.min(text.len());
            let sel = &text[range.clone()];
            let (wrapped, inner) = match f {
                Format::Bold => wrap(sel, "**", "**"),
                Format::Italic => wrap(sel, "_", "_"),
                Format::Strike => wrap(sel, "~~", "~~"),
                Format::Code => wrap(sel, "`", "`"),
                Format::Link => {
                    let label = if sel.is_empty() { "text" } else { sel };
                    let out = format!("[{label}](https://)");
                    // Leave the cursor in the address.
                    let at = out.len() - 1;
                    (out, at..at)
                }
                Format::CodeBlock => wrap(sel, "```\n", "\n```"),
                Format::Quote | Format::Bullets | Format::Numbers => {
                    // Whole lines: extend the selection to line starts.
                    let start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
                    let lines = &text[start..range.end];
                    let out = lines
                        .split('\n')
                        .enumerate()
                        .map(|(i, l)| match f {
                            Format::Quote => format!("> {l}"),
                            Format::Bullets => format!("- {l}"),
                            _ => format!("{}. {l}", i + 1),
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    s.set_selected_range(start..range.end, cx);
                    let end = out.len();
                    s.replace(out, window, cx);
                    s.set_selected_range(start + end..start + end, cx);
                    return;
                }
            };
            s.replace(wrapped, window, cx);
            s.set_selected_range(range.start + inner.start..range.start + inner.end, cx);
        });
        self.input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// The row of formatting buttons shown above the composer.
    pub(super) fn render_format_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        use gpui_kit_material::prelude::IconButton;
        const BUTTONS: [(Format, &str, &str); 9] = [
            (Format::Bold, "format_bold", "Bold (Ctrl+B)"),
            (Format::Italic, "format_italic", "Italic (Ctrl+I)"),
            (Format::Strike, "strikethrough_s", "Strikethrough"),
            (Format::Code, "code", "Inline code"),
            (Format::Link, "link", "Link"),
            (Format::Quote, "format_quote", "Quote"),
            (Format::Bullets, "format_list_bulleted", "Bulleted list"),
            (Format::Numbers, "format_list_numbered", "Numbered list"),
            (Format::CodeBlock, "data_object", "Code block"),
        ];
        enter(
            div().mx(px(12.)).mb(px(6.)).p(px(2.)).rounded_full().bg(c(SURFACE_HI)).flex().flex_wrap().children(
                BUTTONS.iter().map(|&(f, name, label)| {
                    IconButton::new(SharedString::from(format!("fmt-{name}")), sym(name), label)
                        .on_click(cx.listener(move |this, _, window, cx| this.apply_format(f, window, cx)))
                }),
            ),
            "format-bar",
            4.,
        )
        .into_any_element()
    }

    /// Open the system file picker; what is chosen goes to the pre-send preview.
    pub(super) fn pick_files(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Send".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| this.stage_files(paths, cx));
            }
        })
        .detach();
    }

    /// Show files in the pre-send preview (caption, rotate, compress) before uploading.
    pub fn stage_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let staged = self.staged.get_or_insert_with(|| Staged { items: Vec::new(), compress: true });
        staged.items.extend(paths.into_iter().map(|path| StagedItem { path, turns: 0 }));
        cx.notify();
    }

    /// Send what is in the preview: edits applied off the UI thread, the caption on the first.
    pub(super) fn send_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(staged) = self.staged.take() else { return };
        let caption = self.stage_caption.read(cx).value().trim().to_owned();
        self.stage_caption.update(cx, |s, cx| s.set_value("", window, cx));
        let compress = staged.compress;
        let jobs: Vec<(PathBuf, u8)> = staged.items.into_iter().map(|i| (i.path, i.turns)).collect();
        let task = self.rt.spawn_blocking(move || {
            jobs.into_iter()
                .map(|(p, turns)| prepare_image(&p, turns, compress).unwrap_or(p))
                .collect::<Vec<PathBuf>>()
        });
        cx.spawn(async move |this, cx| {
            let Ok(paths) = task.await else { return };
            let caption = (!caption.is_empty()).then_some(caption);
            let items: Vec<(PathBuf, Option<String>)> = paths
                .into_iter()
                .enumerate()
                .map(|(i, p)| (p, if i == 0 { caption.clone() } else { None }))
                .collect();
            let _ = this.update(cx, |this, cx| this.send_files_captioned(items, cx));
        })
        .detach();
        cx.notify();
    }

    /// The pre-send preview: thumbnails (rotate / remove), a caption, and "compress pictures".
    pub(super) fn render_staged(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use gpui_kit_material::prelude::*;
        let staged = self.staged.as_ref()?;
        let n = staged.items.len();
        let any_image = staged.items.iter().any(|i| is_still_image(&i.path));
        let tiles = staged.items.iter().enumerate().map(|(ix, item)| {
            let name = item.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let image = is_still_image(&item.path);
            let preview = if image {
                // The picture is turned when sent; the badge says by how much.
                div()
                    .size_full()
                    .relative()
                    .child(gpui::img(item.path.clone()).size_full().object_fit(gpui::ObjectFit::Cover))
                    .when(item.turns % 4 != 0, |d| {
                        d.child(
                            typo(
                                div()
                                    .absolute()
                                    .bottom(px(4.))
                                    .left(px(4.))
                                    .px(px(6.))
                                    .rounded_full()
                                    .bg(c(ColorRole::INVERSE_SURFACE))
                                    .text_color(c(ColorRole::INVERSE_ON_SURFACE)),
                                TypeRole::LabelSmall,
                            )
                            .child(format!("↻ {}°", 90 * (item.turns % 4) as u32)),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .p(px(6.))
                    .child(icon("description", 28., ON_VAR))
                    .child(typo(div().truncate().max_w_full(), TypeRole::LabelSmall).child(name.clone()))
                    .into_any_element()
            };
            div()
                .id(SharedString::from(format!("staged-{ix}")))
                .relative()
                .flex_none()
                .size(px(112.))
                .rounded(px(16.))
                .overflow_hidden()
                .bg(c(SURFACE_HIER))
                .child(preview)
                .child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .flex()
                        .gap(px(2.))
                        .when(image, |d| {
                            d.child(
                                IconButton::new(SharedString::from(format!("staged-rot-{ix}")), sym("rotate_right"), "Rotate")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(i) = this.staged.as_mut().and_then(|s| s.items.get_mut(ix)) {
                                            i.turns = (i.turns + 1) % 4;
                                        }
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            IconButton::new(SharedString::from(format!("staged-del-{ix}")), sym("close"), "Remove")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(s) = this.staged.as_mut() {
                                        if ix < s.items.len() {
                                            s.items.remove(ix);
                                        }
                                        if s.items.is_empty() {
                                            this.staged = None;
                                        }
                                    }
                                    cx.notify();
                                })),
                        ),
                )
        });
        let compress = staged.compress;
        Some(
            MaterialDialog::new("staged-dialog")
                .modal(true)
                .width(560.)
                .headline(if n == 1 { "Send 1 file".to_owned() } else { format!("Send {n} files") })
                .content(
                    div()
                        .px(px(24.))
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(div().id("staged-strip").flex().gap(px(8.)).overflow_x_scroll().children(tiles))
                        .child(
                            TextField::new("staged-caption", &self.stage_caption)
                                .outlined()
                                .label(tr("Add a caption"))
                                .w_full(),
                        )
                        .when(any_image, |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(typo(div(), TypeRole::BodyMedium).child(tr("Compress pictures")))
                                    .child(
                                        MaterialSwitch::new("staged-compress", tr("Compress pictures"))
                                            .show_label(false)
                                            .checked(compress)
                                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                                if let Some(s) = this.staged.as_mut() {
                                                    s.compress = *on;
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                        }),
                )
                .action(MaterialButton::new("staged-cancel").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.staged = None;
                        cx.notify();
                    }),
                ))
                .action(
                    MaterialButton::new("staged-send")
                        .variant(ButtonVariant::Filled)
                        .icon(sym("send"))
                        .child(tr("Send"))
                        .on_click(cx.listener(|this, _, window, cx| this.send_staged(window, cx))),
                )
                .on_dismiss({
                    let this = cx.entity().downgrade();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.staged = None;
                            cx.notify();
                        });
                    }
                })
                .into_any_element(),
        )
    }

    /// Upload and send files to the room (one message each), showing them while they upload.
    pub(super) fn send_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.send_files_captioned(paths.into_iter().map(|p| (p, None)).collect(), cx);
    }

    /// Like [`Self::send_files`], each with an optional caption.
    pub(super) fn send_files_captioned(&mut self, files: Vec<(PathBuf, Option<String>)>, cx: &mut Context<Self>) {
        let src = self.send_target();
        let Some(tl) = self.sources[src].timeline.clone() else { return };
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        for (path, caption) in files {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tl = tl.clone();
            let (ptx, mut prx) = futures::channel::mpsc::unbounded::<f32>();
            let (done_tx, done_rx) = futures::channel::oneshot::channel();
            let handle = self.rt.spawn(async move {
                let res = tl
                    .send_file_with_progress(&path, caption, move |p| {
                        let _ = ptx.unbounded_send(p);
                    })
                    .await;
                let _ = done_tx.send(res);
            });
            self.uploads.push(super::Upload { id, name: name.clone(), progress: 0., abort: handle.abort_handle() });
            // Progress (coalesced by the channel) until the upload ends.
            cx.spawn(async move |this, cx| {
                while let Some(mut p) = futures::StreamExt::next(&mut prx).await {
                    while let Ok(q) = prx.try_recv() {
                        p = q;
                    }
                    let alive = this.update(cx, |this, cx| {
                        if let Some(u) = this.uploads.iter_mut().find(|u| u.id == id) {
                            u.progress = p;
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
            cx.spawn(async move |this, cx| {
                // A cancelled upload drops the sender: nothing more to say.
                let Ok(res) = done_rx.await else { return };
                let _ = this.update(cx, |this, cx| {
                    this.uploads.retain(|u| u.id != id);
                    if let Err(e) = res {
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
                    .accessible(gpui::Role::ListBoxOption, s.label.clone())
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(c(SELECTED)))
                    .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SELECTED))))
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
        let phone = crate::theme::is_compact(window);
        let q = self.emoji_query.clone();
        q.update(cx, |s, cx| {
            s.set_value("", window, cx);
            if !phone {
                s.focus(window, cx);
            }
        });
        if phone {
            window.blur(cx);
        }
        cx.notify();
    }

    fn pick_emoji(&mut self, e: String, window: &mut Window, cx: &mut Context<Self>) {
        note_emoji_used(&e);
        let phone = crate::theme::is_compact(window);
        match self.emoji_open.take() {
            Some(EmojiTarget::Composer) => {
                self.input.update(cx, |s, cx| {
                    s.insert(e, window, cx);
                    if !phone {
                        s.focus(window, cx);
                    }
                });
                // On mobile, keep the inline emoji keyboard open so multiple emojis can be tapped.
                if phone {
                    self.emoji_open = Some(EmojiTarget::Composer);
                }
            }
            Some(EmojiTarget::Reaction(src, item)) => self.toggle_reaction(src, &item, &e),
            None => {}
        }
        cx.notify();
    }

    /// A custom emoji goes in the composer as `:shortcode:` (sent as the image); a sticker is
    /// sent straight away.
    fn pick_custom(&mut self, e: accord_core::Emote, sticker: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.emoji_open = None;
        if sticker {
            let src = self.send_target();
            if let Some(tl) = self.sources[src].timeline.clone() {
                let tx = self.notice_tx.clone();
                self.rt.spawn(async move {
                    if let Err(err) = tl.send_sticker(&e).await {
                        let _ = tx.unbounded_send(format!("Couldn't send the sticker: {err}"));
                    }
                });
            }
        } else {
            self.input.update(cx, |s, cx| {
                s.insert(format!(":{}: ", e.shortcode), window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// The emoji picker: search, recently used, the nine groups and a skin-tone choice.
    /// On desktop, floats above the composer; on mobile, renders inline under the composer
    /// (like Lampcord's keyboard sheet), pushing the chat timeline up.
    pub(super) fn render_emoji_picker(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let phone = crate::theme::is_compact(window);
        let open = self.emoji_open.is_some();
        let inset = if phone { crate::os::safe_area() } else { crate::os::Insets::default() };
        let panel_h = tween(
            "mobile-emoji-h",
            if phone && open { 320. + inset.bottom } else { 0. },
            MotionToken::DefaultSpatial,
            window,
            cx,
        );
        if !open && (!phone || panel_h <= 1.0) {
            return None;
        }
        let query = self.emoji_query.read(cx).value().to_string();
        // Custom packs: emoji go in the composer; stickers send at once. Not for reactions.
        let custom_ok = matches!(self.emoji_open, Some(EmojiTarget::Composer));
        let has_emotes = custom_ok && self.packs.iter().any(|p| p.emotes.iter().any(|e| e.emoticon));
        let has_stickers = custom_ok && self.packs.iter().any(|p| p.emotes.iter().any(|e| e.sticker));
        let (custom_tab, sticker_tab) = (GROUPS.len(), GROUPS.len() + 1);
        let tab = match self.emoji_group {
            t if t == custom_tab && has_emotes => t,
            t if t == sticker_tab && has_stickers => t,
            t if t < GROUPS.len() => t,
            _ => 0,
        };
        let (group, _, group_name) = GROUPS[tab.min(GROUPS.len() - 1)];
        let q = query.trim().to_lowercase();
        let account = self.summary.key.account;
        let custom_grid = |stickers: bool, this: &Self, cx: &mut Context<Self>| {
            let mut grid =
                div().id("emoji-grid").flex_1().min_h(px(0.)).overflow_y_scroll().flex().flex_col().gap(px(8.));
            for pack in &this.packs {
                let list: Vec<&accord_core::Emote> = pack
                    .emotes
                    .iter()
                    .filter(|e| if stickers { e.sticker } else { e.emoticon })
                    .filter(|e| q.is_empty() || e.shortcode.to_lowercase().contains(&q))
                    .collect();
                if list.is_empty() {
                    continue;
                }
                grid = grid.child(
                    typo(div().px(px(4.)).text_color(c(ON_VAR)), TypeRole::LabelMedium).child(pack.name.clone()),
                );
                let mut cells = div().flex().flex_wrap();
                for e in list {
                    let image = this.avatars.update(cx, |a, cx| a.get(account, Some(&e.url), cx));
                    let size = if stickers { 84. } else { 40. };
                    let pick = e.clone();
                    cells = cells.child(
                        gpui_kit_material::prelude::MaterialTooltip::plain(
                            SharedString::from(format!("ce-tip-{}-{}", pack.name, e.shortcode)),
                            format!(":{}:", e.shortcode),
                        )
                        .trigger(
                            div()
                                .id(SharedString::from(format!("ce-{}-{}", pack.name, e.shortcode)))
                                .accessible(gpui::Role::Button, format!(":{}:", e.shortcode))
                                .size(px(size))
                                .p(px(4.))
                                .rounded(px(12.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SELECTED))))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pick_custom(pick.clone(), stickers, window, cx)
                                }))
                                .child(match image {
                                    Some(img) => gpui::img(img).size_full().into_any_element(),
                                    None => typo(div().truncate(), TypeRole::LabelSmall)
                                        .child(e.shortcode.clone())
                                        .into_any_element(),
                                }),
                        ),
                    );
                }
                grid = grid.child(cells);
            }
            grid
        };
        let mut sections: Vec<(String, Vec<String>)> = Vec::new();
        if tab >= GROUPS.len() {
        } else if query.trim().is_empty() {
            let recent = recent_emoji();
            if !recent.is_empty() {
                sections.push(("Recently used".into(), recent));
            }
            sections.push((group_name.into(), emoji_matches("", group, self.emoji_tone)));
        } else {
            sections.push(("Results".into(), emoji_matches(&query, group, self.emoji_tone)));
        }
        let mut grid = if tab >= GROUPS.len() {
            custom_grid(tab == sticker_tab, self, cx)
        } else {
            div().id("emoji-grid").flex_1().min_h(px(0.)).overflow_y_scroll().flex().flex_col().gap(px(8.))
        };
        for (title, list) in sections {
            grid = grid.child(typo(div().px(px(4.)).text_color(c(ON_VAR)), TypeRole::LabelMedium).child(title));
            let mut cells = div().flex().flex_wrap();
            for e in list {
                let pick = e.clone();
                cells = cells.child(
                    div()
                        .id(SharedString::from(format!("emoji-{e}")))
                        .accessible(gpui::Role::Button, e.clone())
                        .size(px(40.))
                        .rounded(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(24.))
                        .cursor_pointer()
                        .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SELECTED))))
                        .on_click(cx.listener(move |this, _, window, cx| this.pick_emoji(pick.clone(), window, cx)))
                        .child(e),
                );
            }
            grid = grid.child(cells);
        }
        let mut tabs = div().flex().flex_wrap().gap(px(2.));
        let mut all_tabs: Vec<(usize, &str, &str)> =
            GROUPS.iter().enumerate().map(|(i, (_, ic, name))| (i, *ic, *name)).collect();
        if has_emotes {
            all_tabs.push((custom_tab, "add_reaction", "Custom emoji"));
        }
        if has_stickers {
            all_tabs.push((sticker_tab, "sticky_note_2", "Stickers"));
        }
        for (i, ic, name) in all_tabs {
            let selected = i == tab;
            tabs = tabs.child(
                gpui_kit_material::prelude::MaterialTooltip::plain(SharedString::from(format!("etab-tip-{i}")), name)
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
                            .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SELECTED))))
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
            .when(!crate::theme::IS_MOBILE, |d| d.hover(|d| d.bg(c(SELECTED))))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.emoji_tone = TONES[(tone_ix + 1) % TONES.len()].0;
                cx.notify();
            }))
            .child(TONES[tone_ix].1);
        if phone {
            let panel = div()
                .id("mobile-emoji-sheet")
                .w_full()
                .h(px(panel_h.max(0.)))
                .flex_none()
                .overflow_hidden()
                .rounded_t(px(24.))
                .bg(c(ColorRole::SURFACE_CONTAINER))
                .px(px(12.))
                .pt(px(8.))
                .pb(px(inset.bottom + 8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                // Top drag-handle pill (matches Lampcord's keyboard sheet).
                .child(
                    div()
                        .w_full()
                        .pb(px(2.))
                        .flex()
                        .justify_center()
                        .child(div().w(px(36.)).h(px(4.)).rounded_full().bg(c(ON_VAR)).opacity(0.35)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().flex_1().child(
                                gpui_kit_material::prelude::TextField::new("emoji-search", &self.emoji_query)
                                    .label(tr("Search emoji"))
                                    .w_full(),
                            ),
                        )
                        .child(tone)
                        .child(
                            gpui_kit_material::prelude::IconButton::new(
                                "mobile-emoji-close",
                                sym("keyboard_hide"),
                                "Close emoji picker",
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.emoji_open = None;
                                cx.notify();
                            })),
                        ),
                )
                .child(grid)
                .child(tabs);
            return Some(panel.into_any_element());
        }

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
                                .label(tr("Search emoji"))
                                .w_full(),
                        ),
                    )
                    .child(tone),
            )
            .child(tabs)
            .child(grid);
        Some(enter_overlay(panel, "emoji-picker", 12.).into_any_element())
    }
}

/// A poll being written.
pub(super) struct PollDraft {
    pub question: gpui::Entity<gpui_kit::component::input::InputState>,
    pub answers: Vec<gpui::Entity<gpui_kit::component::input::InputState>>,
    pub multiple: bool,
}

/// A location being shared: latitude, longitude, description, and optional live duration.
pub(super) struct LocationDraft {
    pub lat: gpui::Entity<gpui_kit::component::input::InputState>,
    pub lon: gpui::Entity<gpui_kit::component::input::InputState>,
    pub desc: gpui::Entity<gpui_kit::component::input::InputState>,
    /// `None` = static one-time location; `Some(ms)` = live beacon duration (15m / 1h / 8h).
    pub live_ms: Option<u64>,
}

impl ChatView {
    pub(super) fn start_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = |cx: &mut Context<Self>, window: &mut Window| {
            cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx))
        };
        self.poll_draft = Some(PollDraft {
            question: new(cx, window),
            answers: vec![new(cx, window), new(cx, window)],
            multiple: false,
        });
        cx.notify();
    }

    pub(super) fn start_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = |cx: &mut Context<Self>, window: &mut Window| {
            cx.new(|cx| gpui_kit::component::input::InputState::new(window, cx))
        };
        let lat = new(cx, window);
        let lon = new(cx, window);
        let desc = new(cx, window);
        if let Some((la, lo)) = crate::os::current_location() {
            lat.update(cx, |s, cx| s.set_value(format!("{la:.6}"), window, cx));
            lon.update(cx, |s, cx| s.set_value(format!("{lo:.6}"), window, cx));
        }
        self.location_draft = Some(LocationDraft { lat, lon, desc, live_ms: None });
        cx.notify();
    }

    /// The poll and location dialogs.
    pub(super) fn render_drafts(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use gpui_kit_material::prelude::*;
        if let Some(d) = &self.poll_draft {
            let mut answers = div().flex().flex_col().gap(px(8.));
            for (i, a) in d.answers.iter().enumerate() {
                answers = answers.child(
                    TextField::new(SharedString::from(format!("poll-a{i}")), a)
                        .outlined()
                        .label(format!("Option {}", i + 1))
                        .w_full(),
                );
            }
            let multiple = d.multiple;
            return Some(
                MaterialDialog::new("poll-dialog")
                    .modal(true)
                    .width(480.)
                    .headline(tr("Create a poll"))
                    .content(
                        div()
                            .px(px(24.))
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(TextField::new("poll-q", &d.question).outlined().label(tr("Question")).w_full())
                            .child(answers)
                            .child(
                                MaterialButton::new("poll-add")
                                    .variant(ButtonVariant::Text)
                                    .icon(sym("add"))
                                    .child(tr("Add an option"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(d) = &mut this.poll_draft {
                                            if d.answers.len() < 20 {
                                                d.answers.push(
                                                    cx.new(|cx| {
                                                        gpui_kit::component::input::InputState::new(window, cx)
                                                    }),
                                                );
                                            }
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                ListItem::new("poll-multi", tr("Allow several answers"))
                                    .trailing(ListTrailing::Switch(multiple))
                                    .container(SURFACE_HI)
                                    .segment([true; 4])
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(d) = &mut this.poll_draft {
                                            d.multiple = !d.multiple;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .action(
                        MaterialButton::new("poll-cancel").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.poll_draft = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .action(
                        MaterialButton::new("poll-send")
                            .variant(ButtonVariant::Filled)
                            .child(tr("Send poll"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let Some(d) = this.poll_draft.take() else { return };
                                let question = d.question.read(cx).value().trim().to_owned();
                                let answers: Vec<String> = d
                                    .answers
                                    .iter()
                                    .map(|a| a.read(cx).value().trim().to_owned())
                                    .filter(|a| !a.is_empty())
                                    .collect();
                                if question.is_empty() || answers.len() < 2 {
                                    this.composer_notice =
                                        Some("A poll needs a question and at least two options.".into());
                                    this.poll_draft = Some(d);
                                    cx.notify();
                                    return;
                                }
                                let max = if d.multiple { answers.len() as u32 } else { 1 };
                                if let Some(tl) = this.sources[this.send_target()].timeline.clone() {
                                    let tx = this.notice_tx.clone();
                                    this.rt.spawn(async move {
                                        if let Err(e) = tl.send_poll(&question, &answers, max).await {
                                            let _ = tx.unbounded_send(format!("Couldn't send the poll: {e}"));
                                        }
                                    });
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        if let Some(draft) = &self.location_draft {
            let modes: &[(&str, Option<u64>)] = &[
                ("One-time", None),
                ("Live 15m", Some(15 * 60_000)),
                ("Live 1h", Some(60 * 60_000)),
                ("Live 8h", Some(8 * 60 * 60_000)),
            ];
            let selected_live = draft.live_ms;
            let mut mode_row = div().flex().flex_wrap().gap(px(6.));
            for (i, &(label, dur)) in modes.iter().enumerate() {
                let active = selected_live == dur;
                mode_row = mode_row.child(
                    MaterialButton::new(SharedString::from(format!("loc-mode-{i}")))
                        .variant(if active { ButtonVariant::Filled } else { ButtonVariant::Outlined })
                        .child(tr(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = &mut this.location_draft {
                                d.live_ms = dur;
                                cx.notify();
                            }
                        })),
                );
            }
            return Some(
                MaterialDialog::new("location-dialog")
                    .modal(true)
                    .width(460.)
                    .headline(if selected_live.is_some() { tr("Share live location") } else { tr("Share a location") })
                    .supporting_text(tr("Paste coordinates (for example from a map app), or choose a live sharing duration."))
                    .content(
                        div()
                            .px(px(24.))
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(mode_row)
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(div().flex_1().child(
                                        TextField::new("loc-lat", &draft.lat).outlined().label(tr("Latitude")).w_full(),
                                    ))
                                    .child(div().flex_1().child(
                                        TextField::new("loc-lon", &draft.lon).outlined().label(tr("Longitude")).w_full(),
                                    )),
                            )
                            .child(
                                TextField::new("loc-desc", &draft.desc)
                                    .outlined()
                                    .label(tr("Description (optional)"))
                                    .w_full(),
                            ),
                    )
                    .action(
                        MaterialButton::new("loc-cancel").variant(ButtonVariant::Text).child(tr("Cancel")).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.location_draft = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .action(MaterialButton::new("loc-send").variant(ButtonVariant::Filled).child(tr("Share")).on_click(
                        cx.listener(|this, _, _, cx| {
                            let Some(draft) = this.location_draft.take() else { return };
                            // Accept "51.5, -0.12" pasted into the first field too.
                            let lat_text = draft.lat.read(cx).value().to_string();
                            let (la, lo) = match lat_text.split_once(',') {
                                Some((a, b)) => (a.trim().parse::<f64>().ok(), b.trim().parse::<f64>().ok()),
                                None => (lat_text.trim().parse().ok(), draft.lon.read(cx).value().trim().parse().ok()),
                            };
                            let (Some(la), Some(lo)) = (la, lo) else {
                                this.composer_notice = Some("Enter a latitude and a longitude.".into());
                                this.location_draft = Some(draft);
                                cx.notify();
                                return;
                            };
                            let text = draft.desc.read(cx).value().trim().to_owned();
                            if let Some(duration_ms) = draft.live_ms {
                                let label = if text.is_empty() { "Live location".to_owned() } else { text };
                                let src = this.send_target();
                                let key = this.sources[src].key.clone();
                                let mgr = this.mgr.clone();
                                let tx = this.notice_tx.clone();
                                let now_ms = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_millis() as u64)
                                    .unwrap_or(0);
                                let own_user = mgr
                                    .account(&key.account)
                                    .ok()
                                    .and_then(|a| a.client().user_id().map(|u| u.to_string()))
                                    .unwrap_or_else(|| "You".into());
                                this.live_beacons.retain(|b| !b.own);
                                this.live_beacons.push(accord_core::LiveBeacon {
                                    event_id: String::new(),
                                    sender: own_user,
                                    own: true,
                                    description: label.clone(),
                                    timeout_ms: duration_ms,
                                    started_ts: now_ms,
                                    live: true,
                                    last_lat: Some(la),
                                    last_lon: Some(lo),
                                });
                                this.rt.spawn(async move {
                                    let Ok(acct) = mgr.account(&key.account) else { return };
                                    match acct.start_live_location(&key.room, la, lo, &label, duration_ms).await {
                                        Ok(beacon_id) => {
                                            let end = tokio::time::Instant::now()
                                                + std::time::Duration::from_millis(duration_ms);
                                            while tokio::time::Instant::now() < end {
                                                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                                                if let Some((nla, nlo)) = crate::os::current_location() {
                                                    if acct.send_beacon_update(&key.room, &beacon_id, nla, nlo).await.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx.unbounded_send(format!("Couldn't start live location: {e}"));
                                        }
                                    }
                                });
                            } else {
                                let text = if text.is_empty() { format!("Location: {la:.5}, {lo:.5}") } else { text };
                                if let Some(tl) = this.sources[this.send_target()].timeline.clone() {
                                    let tx = this.notice_tx.clone();
                                    this.rt.spawn(async move {
                                        if let Err(e) = tl.send_location(la, lo, &text).await {
                                            let _ = tx.unbounded_send(format!("Couldn't share the location: {e}"));
                                        }
                                    });
                                }
                            }
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Bold,
    Italic,
    Strike,
    Code,
    Link,
    Quote,
    Bullets,
    Numbers,
    CodeBlock,
}

/// Wrap `sel` in markers; returns the new text and where the original text sits in it.
fn wrap(sel: &str, open: &str, close: &str) -> (String, std::ops::Range<usize>) {
    // Already wrapped: unwrap instead (so the button toggles).
    if sel.len() >= open.len() + close.len() && sel.starts_with(open) && sel.ends_with(close) {
        let inner = &sel[open.len()..sel.len() - close.len()];
        return (inner.to_owned(), 0..inner.len());
    }
    (format!("{open}{sel}{close}"), open.len()..open.len() + sel.len())
}
