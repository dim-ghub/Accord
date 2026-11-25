//! Custom emoji and sticker packs (`im.ponies`, MSC2545): your own pack, the room's packs and
//! packs from rooms you've added, plus sending stickers and messages with custom emoji.

use matrix_sdk::ruma::{
    events::{
        room::{message::RoomMessageEventContent, ImageInfo},
        sticker::StickerEventContent,
        GlobalAccountDataEventType, StateEventType,
    },
    OwnedMxcUri, RoomId,
};
use serde_json::Value;

use crate::{account::Account, timeline::RoomTimeline, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emote {
    /// Without colons.
    pub shortcode: String,
    /// `mxc://` address.
    pub url: String,
    pub body: String,
    /// Usable inline in messages.
    pub emoticon: bool,
    /// Usable as a sticker.
    pub sticker: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmotePack {
    pub name: String,
    pub emotes: Vec<Emote>,
}

fn usage(v: Option<&Value>) -> Option<(bool, bool)> {
    let list = v?.as_array()?;
    let has = |s: &str| list.iter().any(|u| u.as_str() == Some(s));
    Some((has("emoticon"), has("sticker")))
}

/// One pack's content.
fn parse_pack(content: &Value, fallback_name: &str) -> Option<EmotePack> {
    let pack = content.get("pack");
    let name = pack.and_then(|p| p.get("display_name")).and_then(Value::as_str).unwrap_or(fallback_name).to_owned();
    // Unspecified usage means both.
    let (pack_emoticon, pack_sticker) = usage(pack.and_then(|p| p.get("usage"))).unwrap_or((true, true));
    let images = content.get("images")?.as_object()?;
    let mut emotes: Vec<Emote> = images
        .iter()
        .filter_map(|(code, img)| {
            let url = img.get("url")?.as_str()?.to_owned();
            if !url.starts_with("mxc://") {
                return None;
            }
            let (emoticon, sticker) = usage(img.get("usage")).unwrap_or((pack_emoticon, pack_sticker));
            Some(Emote {
                shortcode: code.trim_matches(':').to_owned(),
                body: img.get("body").and_then(Value::as_str).unwrap_or(code).to_owned(),
                url,
                emoticon,
                sticker,
            })
        })
        .collect();
    emotes.sort_by(|a, b| a.shortcode.cmp(&b.shortcode));
    (!emotes.is_empty()).then_some(EmotePack { name, emotes })
}

impl Account {
    /// Packs usable in `room`: yours, the room's own, then rooms you've added packs from.
    pub async fn emote_packs(&self, room: &RoomId) -> Vec<EmotePack> {
        let mut out = Vec::new();
        // From what sync delivered, not the server: most people have no packs, and asking for
        // missing account data only earns a 404.
        let account = self.client.account();
        let global = |t: &str| GlobalAccountDataEventType::from(t);
        if let Ok(Some(raw)) = account.account_data_raw(global("im.ponies.user_emotes")).await {
            if let Ok(v) = serde_json::from_str::<Value>(raw.json().get()) {
                out.extend(parse_pack(&v, "Your emoji"));
            }
        }
        let room_packs = |r: matrix_sdk::Room, key: Option<String>| async move {
            let mut packs = Vec::new();
            let fallback = r.name().unwrap_or_else(|| "Room emoji".into());
            let Ok(events) = r.get_state_events(StateEventType::from("im.ponies.room_emotes")).await else {
                return packs;
            };
            for ev in events {
                let json = match &ev {
                    matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(raw) => raw.json().get(),
                    matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(raw) => raw.json().get(),
                };
                let Ok(v) = serde_json::from_str::<Value>(json) else { continue };
                let state_key = v.get("state_key").and_then(Value::as_str).unwrap_or_default();
                if key.as_deref().is_some_and(|k| k != state_key) {
                    continue;
                }
                if let Some(content) = v.get("content") {
                    packs.extend(parse_pack(content, &fallback));
                }
            }
            packs
        };
        if let Some(r) = self.client.get_room(room) {
            out.extend(room_packs(r, None).await);
        }
        if let Ok(Some(raw)) = account.account_data_raw(global("im.ponies.emote_rooms")).await {
            if let Ok(v) = serde_json::from_str::<Value>(raw.json().get()) {
                if let Some(rooms) = v.get("rooms").and_then(Value::as_object) {
                    for (id, keys) in rooms {
                        let Ok(id) = RoomId::parse(id) else { continue };
                        if id == room {
                            continue;
                        }
                        let Some(r) = self.client.get_room(&id) else { continue };
                        for key in keys.as_object().map(|k| k.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                            out.extend(room_packs(r.clone(), Some(key)).await);
                        }
                    }
                }
            }
        }
        out
    }
}

/// Markdown text with `:shortcode:` emoji as HTML (inline images).
pub fn html_with_emotes(markdown: &str, emotes: &[(String, String)]) -> Option<String> {
    use matrix_sdk::ruma::events::room::message::FormattedBody;
    if !emotes.iter().any(|(code, _)| markdown.contains(&format!(":{code}:"))) {
        return None;
    }
    let mut html = FormattedBody::markdown(markdown).map(|f| f.body).unwrap_or_else(|| {
        markdown.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\n', "<br>")
    });
    for (code, url) in emotes {
        let tag = format!(":{code}:");
        if html.contains(&tag) {
            let esc = code.replace('"', "&quot;");
            html = html.replace(
                &tag,
                &format!("<img data-mx-emoticon src=\"{url}\" alt=\":{esc}:\" title=\":{esc}:\" height=\"32\">"),
            );
        }
    }
    Some(html)
}

impl RoomTimeline {
    /// Send Markdown text; `:shortcode:` for any of `emotes` (shortcode, mxc) becomes the image.
    pub async fn send_text_with_emotes(&self, markdown: &str, emotes: &[(String, String)]) -> Result<()> {
        match html_with_emotes(markdown, emotes) {
            Some(html) => {
                self.inner().send(RoomMessageEventContent::text_html(markdown, html).into()).await?;
                Ok(())
            }
            None => self.send_text(markdown).await,
        }
    }

    pub async fn send_sticker(&self, emote: &Emote) -> Result<()> {
        let url: OwnedMxcUri = emote.url.as_str().into();
        if !url.is_valid() {
            return Err(Error::Invalid("not an mxc:// address".into()));
        }
        let content = StickerEventContent::new(emote.body.clone(), ImageInfo::new(), url);
        self.inner().send(content.into()).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_parsing() {
        let v: Value = serde_json::json!({
            "pack": {"display_name": "Cats", "usage": ["emoticon"]},
            "images": {
                "blobcat": {"url": "mxc://x/1"},
                "big": {"url": "mxc://x/2", "usage": ["sticker"], "body": "Big cat"},
                "bad": {"url": "https://no"}
            }
        });
        let p = parse_pack(&v, "x").unwrap();
        assert_eq!(p.name, "Cats");
        assert_eq!(p.emotes.len(), 2);
        assert!(p.emotes[1].emoticon && !p.emotes[1].sticker);
        assert!(!p.emotes[0].emoticon && p.emotes[0].sticker && p.emotes[0].body == "Big cat");
    }

    #[test]
    fn emote_html() {
        let e = vec![("blobcat".to_owned(), "mxc://x/1".to_owned())];
        assert_eq!(html_with_emotes("hi", &e), None);
        let h = html_with_emotes("hi :blobcat:", &e).unwrap();
        assert!(h.contains("<img data-mx-emoticon src=\"mxc://x/1\""), "{h}");
    }
}
