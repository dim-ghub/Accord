//! Thin, account-aware wrapper over `matrix_sdk_ui::Timeline`.

use std::{future::IntoFuture, path::Path, sync::Arc};

use matrix_sdk::{
    room::edit::EditedContent,
    ruma::{
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::room::message::{RoomMessageEventContent, RoomMessageEventContentWithoutRelation},
        OwnedEventId, RoomId,
    },
};
use matrix_sdk_ui::timeline::{AttachmentConfig, RoomExt, Timeline, TimelineEventItemId, TimelineItem};

use futures_util::FutureExt;

use crate::{account::Account, rooms::RoomKey, Error, Result};

/// Escape text for inclusion in HTML.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A plain-text rendering of simple HTML: tags dropped (`<br>` and block ends become line
/// breaks) and the common entities decoded. Used as the body of `/html` messages.
pub fn html_to_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            out.push_str(&rest[lt..]);
            rest = "";
            break;
        };
        let tag = rest[lt + 1..lt + gt].trim().to_ascii_lowercase();
        let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        if matches!(name, "br" | "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
            && (name == "br" || tag.starts_with('/'))
        {
            out.push('\n');
        }
        rest = &rest[lt + gt + 1..];
    }
    out.push_str(rest);
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    out.trim().to_owned()
}

/// One poll in a room's history (see [`RoomTimeline::polls`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollSummary {
    pub event_id: String,
    pub question: String,
    pub sender: String,
    pub own: bool,
    /// When it was started (ms since the epoch).
    pub timestamp: u64,
    pub votes: usize,
    pub ended: bool,
}

impl PollSummary {
    /// Split into (active, ended), keeping order.
    pub fn split(polls: Vec<PollSummary>) -> (Vec<PollSummary>, Vec<PollSummary>) {
        polls.into_iter().partition(|p| !p.ended)
    }
}

/// A live timeline for one room of one account. Cheap to clone.
#[derive(Clone)]
pub struct RoomTimeline {
    pub key: RoomKey,
    inner: Arc<Timeline>,
}

impl RoomTimeline {
    /// The SDK timeline, for subscribing to items and anything not wrapped here.
    pub fn inner(&self) -> &Arc<Timeline> {
        &self.inner
    }

    /// Current items plus a stream of `VectorDiff`s.
    pub async fn subscribe(
        &self,
    ) -> (
        eyeball_im::Vector<Arc<TimelineItem>>,
        impl futures_util::Stream<Item = Vec<eyeball_im::VectorDiff<Arc<TimelineItem>>>> + use<>,
    ) {
        self.inner.subscribe().await
    }

    /// Load older history. Returns `true` when the start of the room is reached.
    pub fn paginate_back<'a>(&'a self, events: u16) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        async move { Ok(self.inner.paginate_backwards(events).await?) }.boxed()
    }

    /// Send Markdown-formatted text (goes through the send queue: works offline, retries).
    pub fn send_text<'a>(&'a self, markdown: &'a str) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            self.inner.send(RoomMessageEventContent::text_markdown(markdown).into()).await?;
            Ok(())
        }
        .boxed()
    }

    /// Send text exactly as typed (no Markdown).
    pub async fn send_plain(&self, text: &str) -> Result<()> {
        self.inner.send(RoomMessageEventContent::text_plain(text).into()).await?;
        Ok(())
    }

    /// Send raw HTML (`/html`), with `plain` as the body for clients without HTML.
    pub async fn send_html(&self, html: &str, plain: &str) -> Result<()> {
        self.inner.send(RoomMessageEventContent::text_html(plain, html).into()).await?;
        Ok(())
    }

    /// Send text hidden behind a spoiler (`data-mx-spoiler`).
    pub async fn send_spoiler(&self, text: &str) -> Result<()> {
        let html = format!("<span data-mx-spoiler>{}</span>", escape_html(text));
        self.send_html(&html, &format!("[Spoiler] {text}")).await
    }

    pub fn send_emote<'a>(&'a self, markdown: &'a str) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            self.inner.send(RoomMessageEventContent::emote_markdown(markdown).into()).await?;
            Ok(())
        }
        .boxed()
    }

    pub fn reply_text<'a>(
        &'a self,
        markdown: &'a str,
        in_reply_to: OwnedEventId,
    ) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            let content = RoomMessageEventContentWithoutRelation::text_markdown(markdown);
            self.inner.send_reply(content, in_reply_to).await?;
            Ok(())
        }
        .boxed()
    }

    pub fn edit_text<'a>(
        &'a self,
        item: &'a TimelineEventItemId,
        markdown: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            let content = RoomMessageEventContentWithoutRelation::text_markdown(markdown);
            self.inner.edit(item, EditedContent::RoomMessage(content)).await?;
            Ok(())
        }
        .boxed()
    }

    /// Returns `true` if the reaction was added, `false` if removed.
    pub fn toggle_reaction<'a>(
        &'a self,
        item: &'a TimelineEventItemId,
        key: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        async move { Ok(self.inner.toggle_reaction(item, key).await?) }.boxed()
    }

    pub fn redact<'a>(
        &'a self,
        item: &'a TimelineEventItemId,
        reason: Option<&'a str>,
    ) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            self.inner.redact(item, reason).await?;
            Ok(())
        }
        .boxed()
    }

    /// Upload and send a file. The MIME type is guessed from the extension.
    pub fn send_file<'a>(
        &'a self,
        path: &'a Path,
        caption: Option<String>,
    ) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            let mime = mime_for(path);
            let config = AttachmentConfig {
                caption: caption.map(matrix_sdk::ruma::events::room::message::TextMessageEventContent::markdown),
                ..Default::default()
            };
            self.inner
                .send_attachment(path.to_owned(), mime, config)
                .into_future()
                .boxed()
                .await
                .map_err(Error::from)?;
            Ok(())
        }
        .boxed()
    }

    /// Like [`Self::send_file`], reporting upload progress as a fraction (0–1). Dropping the
    /// future cancels the upload.
    pub async fn send_file_with_progress(
        &self,
        path: &Path,
        caption: Option<String>,
        progress: impl Fn(f32) + Send + 'static,
    ) -> Result<()> {
        let mime = mime_for(path);
        let config = AttachmentConfig {
            caption: caption.map(matrix_sdk::ruma::events::room::message::TextMessageEventContent::markdown),
            ..Default::default()
        };
        let send = self.inner.send_attachment(path.to_owned(), mime, config);
        let mut sub = send.subscribe_to_send_progress();
        let watch = tokio::spawn(async move {
            while let Some(p) = sub.next().await {
                if p.total > 0 {
                    progress(p.current as f32 / p.total as f32);
                }
            }
        });
        let res = send.into_future().await;
        watch.abort();
        res.map_err(Error::from)?;
        Ok(())
    }

    /// Send a recorded voice message (Ogg Opus) with its length and waveform (bars, 0–1).
    pub async fn send_voice(&self, ogg_opus: Vec<u8>, duration: std::time::Duration, waveform: Vec<f32>) -> Result<()> {
        use matrix_sdk::attachment::{AttachmentInfo, BaseAudioInfo};
        use matrix_sdk_ui::timeline::AttachmentSource;
        let size = matrix_sdk::ruma::UInt::new(ogg_opus.len() as u64);
        let config = AttachmentConfig {
            info: Some(AttachmentInfo::Voice(BaseAudioInfo {
                duration: Some(duration),
                size,
                waveform: Some(waveform),
            })),
            ..Default::default()
        };
        let mime: mime::Mime = "audio/ogg".parse().expect("valid mime");
        let source = AttachmentSource::Data { bytes: ogg_opus, filename: "Voice message.ogg".into() };
        self.inner.send_attachment(source, mime, config).into_future().await.map_err(Error::from)?;
        Ok(())
    }

    /// Send a read receipt for the latest event and clear the unread marker.
    pub fn mark_read<'a>(&'a self) -> futures_util::future::BoxFuture<'a, Result<bool>> {
        async move { Ok(self.inner.mark_as_read(ReceiptType::Read).await?) }.boxed()
    }
}

fn mime_for(path: &Path) -> mime::Mime {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "png" => mime::IMAGE_PNG,
        "jpg" | "jpeg" => mime::IMAGE_JPEG,
        "gif" => mime::IMAGE_GIF,
        "webp" => "image/webp".parse().unwrap(),
        "svg" => mime::IMAGE_SVG,
        "mp4" => "video/mp4".parse().unwrap(),
        "webm" => "video/webm".parse().unwrap(),
        "mp3" => "audio/mpeg".parse().unwrap(),
        "ogg" | "opus" => "audio/ogg".parse().unwrap(),
        "pdf" => mime::APPLICATION_PDF,
        "txt" => mime::TEXT_PLAIN,
        _ => mime::APPLICATION_OCTET_STREAM,
    }
}

impl Account {
    /// Open (or reuse) the live timeline for a room.
    pub fn timeline<'a>(&'a self, room: &'a RoomId) -> futures_util::future::BoxFuture<'a, Result<RoomTimeline>> {
        async move {
            if let Some(t) = self.timelines.lock().unwrap().get(room) {
                return Ok(RoomTimeline { key: self.key(room), inner: t.clone() });
            }
            let r = self.room(room)?;
            let tl = Arc::new(r.timeline().await?);
            let tl = self.timelines.lock().unwrap().entry(room.to_owned()).or_insert(tl).clone();
            Ok(RoomTimeline { key: self.key(room), inner: tl })
        }
        .boxed()
    }

    /// Drop a cached timeline (e.g. when the room view closes and memory matters).
    pub fn close_timeline(&self, room: &RoomId) {
        self.timelines.lock().unwrap().remove(room);
    }
}

/// A message found by server-side search.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub event_id: String,
    pub sender: String,
    pub body: String,
    pub timestamp_ms: u64,
}

/// OpenGraph-style preview of a link, from the homeserver.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UrlPreview {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site: Option<String>,
    /// `mxc://` URI of the preview image.
    pub image: Option<String>,
}

impl RoomTimeline {
    /// Pin or unpin a message for everyone in the room.
    pub async fn set_pinned(&self, event_id: &str, pinned: bool) -> Result<()> {
        let id = matrix_sdk::ruma::EventId::parse(event_id).map_err(|e| Error::Invalid(e.to_string()))?;
        let room = self.inner.room();
        if pinned {
            room.pin_event(&id).await?;
        } else {
            room.unpin_event(&id).await?;
        }
        Ok(())
    }

    /// IDs of the pinned messages, oldest first.
    pub fn pinned_ids(&self) -> Vec<String> {
        self.inner.room().pinned_event_ids().unwrap_or_default().iter().map(|e| e.to_string()).collect()
    }

    /// Vote in a poll (`answers` are answer IDs; one for a single-choice poll).
    pub async fn vote(&self, poll_start: &str, answers: Vec<String>) -> Result<()> {
        use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
        let id = matrix_sdk::ruma::OwnedEventId::try_from(poll_start).map_err(|e| Error::Invalid(e.to_string()))?;
        self.inner.send(UnstablePollResponseEventContent::new(answers, id).into()).await?;
        Ok(())
    }

    /// End a poll (`m.poll.end`). Allowed for its creator and for anyone who may remove
    /// others' messages. `text` is the fallback shown by clients without poll support.
    pub async fn end_poll(&self, poll_start: &str, text: Option<&str>) -> Result<()> {
        use matrix_sdk::ruma::events::poll::unstable_end::UnstablePollEndEventContent;
        let id = matrix_sdk::ruma::OwnedEventId::try_from(poll_start).map_err(|e| Error::Invalid(e.to_string()))?;
        let text = text.filter(|t| !t.trim().is_empty()).unwrap_or("The poll has ended");
        self.inner.send(UnstablePollEndEventContent::new(text, id).into()).await?;
        Ok(())
    }

    /// The polls among `items` (as loaded in a timeline), newest first.
    pub fn polls<'a>(items: impl IntoIterator<Item = &'a Arc<TimelineItem>>) -> Vec<PollSummary> {
        let mut out: Vec<PollSummary> = items
            .into_iter()
            .filter_map(|item| {
                let ev = item.as_event()?;
                let poll = ev.content().as_poll()?;
                let r = poll.results();
                Some(PollSummary {
                    event_id: ev.event_id()?.to_string(),
                    question: r.question.clone(),
                    sender: ev.sender().to_string(),
                    own: ev.is_own(),
                    timestamp: u64::from(ev.timestamp().0),
                    votes: r.votes.values().map(Vec::len).sum(),
                    ended: r.end_time.is_some(),
                })
            })
            .collect();
        out.sort_by_key(|p| std::cmp::Reverse(p.timestamp));
        out
    }

    /// Create a poll (single choice unless `max_selections` > 1).
    pub async fn send_poll(&self, question: &str, answers: &[String], max_selections: u32) -> Result<()> {
        use matrix_sdk::ruma::events::poll::{
            start::PollKind,
            unstable_start::{
                NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
                UnstablePollStartContentBlock,
            },
        };
        let answers: Vec<UnstablePollAnswer> =
            answers.iter().enumerate().map(|(i, a)| UnstablePollAnswer::new(format!("a{i}"), a.clone())).collect();
        let answers = UnstablePollAnswers::try_from(answers).map_err(|_| Error::Invalid("2 to 20 answers".into()))?;
        let mut block = UnstablePollStartContentBlock::new(question.to_owned(), answers);
        block.kind = PollKind::Disclosed;
        block.max_selections = max_selections.max(1).into();
        let content = NewUnstablePollStartEventContent::new(block);
        self.inner
            .send(matrix_sdk::ruma::events::AnyMessageLikeEventContent::UnstablePollStart(content.into()))
            .await?;
        Ok(())
    }

    /// Share a location (`geo:` URI built from latitude and longitude).
    pub async fn send_location(&self, latitude: f64, longitude: f64, description: &str) -> Result<()> {
        self.inner
            .send_location(description.to_owned(), format!("geo:{latitude},{longitude}"), None, None, None, None)
            .await?;
        Ok(())
    }

    /// Retry a message that failed to send, or give up on it.
    pub async fn retry_send(&self, id: &TimelineEventItemId) -> Result<()> {
        self.inner.retry_send(id, matrix_sdk_ui::timeline::SendTarget::Event).await?;
        Ok(())
    }

    pub async fn abort_send(&self, id: &TimelineEventItemId) -> Result<()> {
        self.inner.abort_send(id, matrix_sdk_ui::timeline::SendTarget::Event).await?;
        Ok(())
    }

    /// Mark everything read with a public or private read receipt.
    pub async fn mark_read_with(&self, private: bool) -> Result<bool> {
        let kind = if private { ReceiptType::ReadPrivate } else { ReceiptType::Read };
        Ok(self.inner.mark_as_read(kind).await?)
    }
}

impl Account {
    /// A timeline of one thread (its root and replies). Messages sent on it go to the thread.
    pub async fn thread_timeline(&self, room: &RoomId, root: &str) -> Result<RoomTimeline> {
        use matrix_sdk_ui::timeline::TimelineFocus;
        let id = OwnedEventId::try_from(root).map_err(|e| Error::Invalid(e.to_string()))?;
        let r = self.room(room)?;
        let tl = r.timeline_builder().with_focus(TimelineFocus::Thread { thread_id: id }).build().await?;
        Ok(RoomTimeline { key: self.key(room), inner: Arc::new(tl) })
    }

    /// Who is typing in `room` (display names, excluding this account), as it changes.
    pub fn typing_stream(&self, room: &RoomId) -> Result<impl futures_util::Stream<Item = Vec<String>> + use<>> {
        let r = self.room(room)?;
        let (guard, mut rx) = r.subscribe_to_typing_notifications();
        Ok(async_stream::stream! {
            let _guard = guard;
            while let Ok(users) = rx.recv().await {
                let mut names = Vec::new();
                for u in users {
                    let name = match r.get_member_no_sync(&u).await {
                        Ok(Some(m)) => m.name().to_owned(),
                        _ => u.localpart().to_owned(),
                    };
                    names.push(name);
                }
                yield names;
            }
        })
    }

    /// Server-side message search in one room (unencrypted rooms only; the server cannot read
    /// encrypted messages).
    pub async fn search_messages(&self, room: &RoomId, term: &str) -> Result<Vec<SearchHit>> {
        use matrix_sdk::ruma::api::client::search::search_events::v3::{Categories, Criteria, Request};
        let mut criteria = Criteria::new(term.to_owned());
        criteria.filter.rooms = Some(vec![room.to_owned()]);
        let mut categories = Categories::new();
        categories.room_events = Some(criteria);
        let res = self.client.send(Request::new(categories)).await?;
        let mut out = Vec::new();
        for hit in res.search_categories.room_events.results {
            let Some(raw) = hit.result else { continue };
            let v: serde_json::Value = match raw.deserialize_as() {
                Ok(v) => v,
                Err(_) => continue,
            };
            out.push(SearchHit {
                event_id: v["event_id"].as_str().unwrap_or_default().to_owned(),
                sender: v["sender"].as_str().unwrap_or_default().to_owned(),
                body: v["content"]["body"].as_str().unwrap_or_default().to_owned(),
                timestamp_ms: v["origin_server_ts"].as_u64().unwrap_or_default(),
            });
        }
        Ok(out)
    }

    /// Search messages on this device (works in encrypted rooms): the history already loaded,
    /// then up to about a thousand older messages fetched for the purpose. Newest first.
    pub async fn search_local(&self, room: &RoomId, term: &str) -> Result<Vec<SearchHit>> {
        const WANT: usize = 50;
        let term = term.trim().to_lowercase();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let cache = self.client.event_cache().ok_or_else(|| Error::Other("no event cache".into()))?;
        let (room_cache, _handles) = cache.room(room).await.map_err(Error::other)?;
        let hit = |e: &matrix_sdk::deserialized_responses::TimelineEvent| -> Option<SearchHit> {
            let v: serde_json::Value = e.raw().deserialize_as().ok()?;
            if v["type"] != "m.room.message" || v["content"]["m.new_content"].is_object() {
                return None;
            }
            let body = v["content"]["body"].as_str()?;
            body.to_lowercase().contains(&term).then(|| SearchHit {
                event_id: v["event_id"].as_str().unwrap_or_default().to_owned(),
                sender: v["sender"].as_str().unwrap_or_default().to_owned(),
                body: body.to_owned(),
                timestamp_ms: v["origin_server_ts"].as_u64().unwrap_or_default(),
            })
        };
        let mut out: Vec<SearchHit> =
            room_cache.events().await.map_err(Error::other)?.iter().rev().filter_map(hit).collect();
        let pagination = room_cache.pagination();
        for _ in 0..10 {
            if out.len() >= WANT {
                break;
            }
            let Ok(page) = pagination.run_backwards_once(100).await else { break };
            out.extend(page.events.iter().filter_map(hit));
            if page.reached_start {
                break;
            }
        }
        out.truncate(WANT);
        Ok(out)
    }

    /// The homeserver's preview of a web link.
    pub async fn url_preview(&self, url: &str) -> Result<UrlPreview> {
        use matrix_sdk::ruma::api::client::authenticated_media::get_media_preview::v1::Request;
        use std::sync::atomic::Ordering;
        if self.no_url_previews.load(Ordering::Relaxed) {
            return Ok(UrlPreview::default());
        }
        let res = match self.client.send(Request::new(url.to_owned())).await {
            Ok(r) => r,
            Err(e) => {
                let unsupported = e.as_client_api_error().is_some_and(|c| {
                    matches!(c.error_kind(), Some(matrix_sdk::ruma::api::error::ErrorKind::Unrecognized))
                });
                if unsupported {
                    self.no_url_previews.store(true, Ordering::Relaxed);
                }
                return Err(e.into());
            }
        };
        let Some(data) = res.data else { return Ok(UrlPreview::default()) };
        let v: serde_json::Value = serde_json::from_str(data.get()).unwrap_or_default();
        let s = |k: &str| v[k].as_str().map(ToOwned::to_owned).filter(|s| !s.is_empty());
        Ok(UrlPreview {
            title: s("og:title"),
            description: s("og:description"),
            site: s("og:site_name"),
            image: s("og:image").filter(|i| i.starts_with("mxc://")),
        })
    }

    /// Start sharing live location in `room` (MSC3489 / `org.matrix.msc3672.beacon_info`) and
    /// immediately publish the first `org.matrix.msc3672.beacon` point. Returns the
    /// `beacon_info` event ID so subsequent updates can reference it.
    pub async fn start_live_location(
        &self,
        room: &RoomId,
        latitude: f64,
        longitude: f64,
        description: &str,
        duration_ms: u64,
    ) -> Result<String> {
        let r = self.room(room)?;
        let user_id = self.client.user_id().ok_or_else(|| Error::other("not signed in"))?.to_string();
        let now_ms = now_unix_ms();
        let info_content = serde_json::json!({
            "description": description,
            "timeout": duration_ms,
            "live": true,
            "org.matrix.msc3488.ts": now_ms,
            "org.matrix.msc3488.asset": { "type": "m.self" }
        });
        let res = r
            .send_state_event_raw("org.matrix.msc3672.beacon_info", &user_id, info_content)
            .await?;
        let beacon_info_id = res.event_id.to_string();
        let _ = self.send_beacon_update(room, &beacon_info_id, latitude, longitude).await;
        Ok(beacon_info_id)
    }

    /// Publish a live location point (`org.matrix.msc3672.beacon`) referencing `beacon_info_id`.
    pub async fn send_beacon_update(
        &self,
        room: &RoomId,
        beacon_info_id: &str,
        latitude: f64,
        longitude: f64,
    ) -> Result<()> {
        let r = self.room(room)?;
        let now_ms = now_unix_ms();
        let content = serde_json::json!({
            "org.matrix.msc3488.location": {
                "uri": format!("geo:{latitude},{longitude}"),
            },
            "org.matrix.msc3488.ts": now_ms,
            "m.relates_to": {
                "rel_type": "m.reference",
                "event_id": beacon_info_id,
            }
        });
        r.send_raw("org.matrix.msc3672.beacon", content).await?;
        Ok(())
    }

    /// Stop this account's active live location beacon in `room`.
    pub async fn stop_live_location(&self, room: &RoomId) -> Result<()> {
        let r = self.room(room)?;
        let user_id = self.client.user_id().ok_or_else(|| Error::other("not signed in"))?.to_string();
        let now_ms = now_unix_ms();
        let info_content = serde_json::json!({
            "live": false,
            "timeout": 0,
            "org.matrix.msc3488.ts": now_ms,
            "org.matrix.msc3488.asset": { "type": "m.self" }
        });
        r.send_state_event_raw("org.matrix.msc3672.beacon_info", &user_id, info_content).await?;
        Ok(())
    }

    /// Currently active live location beacons (`org.matrix.msc3672.beacon_info`) in `room`.
    pub async fn live_beacons(&self, room: &RoomId) -> Result<Vec<LiveBeacon>> {
        let r = self.room(room)?;
        let own = self.client.user_id().map(|u| u.to_string());
        let now_ms = now_unix_ms();
        let raw_events = r
            .get_state_events(matrix_sdk::ruma::events::StateEventType::from("org.matrix.msc3672.beacon_info"))
            .await?;
        let mut out = Vec::new();
        for ev in raw_events {
            let raw_str = match &ev {
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Sync(r) => r.json().get(),
                matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState::Stripped(r) => r.json().get(),
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(raw_str) else { continue };
            let content = &v["content"];
            if !content["live"].as_bool().unwrap_or(false) {
                continue;
            }
            let sender = v["sender"].as_str().or_else(|| v["state_key"].as_str()).unwrap_or_default().to_owned();
            let started_ts = content["org.matrix.msc3488.ts"]
                .as_u64()
                .or_else(|| v["origin_server_ts"].as_u64())
                .unwrap_or(0);
            let timeout_ms = content["timeout"].as_u64().unwrap_or(0);
            let beacon = LiveBeacon {
                event_id: v["event_id"].as_str().unwrap_or_default().to_owned(),
                own: own.as_deref() == Some(sender.as_str()),
                sender,
                description: content["description"].as_str().unwrap_or("Live location").to_owned(),
                timeout_ms,
                started_ts,
                live: true,
                last_lat: None,
                last_lon: None,
            };
            if beacon.is_active(now_ms) {
                out.push(beacon);
            }
        }
        out.sort_by_key(|b| b.started_ts);
        Ok(out)
    }
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// An active live location sharing session (`org.matrix.msc3672.beacon_info` / MSC3489).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveBeacon {
    pub event_id: String,
    pub sender: String,
    pub own: bool,
    pub description: String,
    pub timeout_ms: u64,
    pub started_ts: u64,
    pub live: bool,
    pub last_lat: Option<f64>,
    pub last_lon: Option<f64>,
}

impl LiveBeacon {
    pub fn expires_ts(&self) -> u64 {
        self.started_ts.saturating_add(self.timeout_ms)
    }

    pub fn is_active(&self, now_ms: u64) -> bool {
        self.live && self.expires_ts() > now_ms
    }

    pub fn remaining_label(&self, now_ms: u64) -> String {
        let rem_ms = self.expires_ts().saturating_sub(now_ms);
        let mins = rem_ms / 60_000;
        if mins >= 60 {
            format!("{}h {}m left", mins / 60, mins % 60)
        } else if mins >= 1 {
            format!("{mins}m left")
        } else {
            "<1m left".into()
        }
    }
}

/// Parse a `geo:lat,lon[;u=...]` URI into `(latitude, longitude)`.
pub fn parse_geo_uri(uri: &str) -> Option<(f64, f64)> {
    let coords = uri.trim().strip_prefix("geo:")?.split(';').next()?;
    let (lat, lon) = coords.split_once(',')?;
    Some((lat.trim().parse().ok()?, lon.trim().parse().ok()?))
}

/// OpenStreetMap slippy-map tile URL for a preview thumbnail around `(lat, lon)` at `zoom`.
pub fn osm_tile_url(lat: f64, lon: f64, zoom: u8) -> String {
    let lat_clamped = lat.clamp(-85.0511, 85.0511);
    let n = (1u64 << zoom) as f64;
    let x = ((lon + 180.0) / 360.0 * n).floor().clamp(0.0, n - 1.0) as u64;
    let lat_rad = lat_clamped.to_radians();
    let y = ((1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) / 2.0 * n)
        .floor()
        .clamp(0.0, n - 1.0) as u64;
    format!("https://tile.openstreetmap.org/{zoom}/{x}/{y}.png")
}

#[cfg(test)]
mod html_tests {
    use super::{escape_html, html_to_plain};

    #[test]
    fn escapes() {
        assert_eq!(escape_html("<b>&'\""), "&lt;b&gt;&amp;&#39;&quot;");
    }

    #[test]
    fn strips_tags() {
        assert_eq!(html_to_plain("<b>Hi</b> &amp; <i>bye</i>"), "Hi & bye");
        assert_eq!(html_to_plain("<p>one</p><p>two</p>"), "one\ntwo");
        assert_eq!(html_to_plain("a<br/>b"), "a\nb");
        assert_eq!(html_to_plain("1 < 2"), "1 < 2");
    }
}

#[cfg(test)]
mod poll_tests {
    use super::PollSummary;

    fn poll(id: &str, ended: bool) -> PollSummary {
        PollSummary {
            event_id: id.into(),
            question: "Q".into(),
            sender: "@a:b".into(),
            own: false,
            timestamp: 0,
            votes: 0,
            ended,
        }
    }

    #[test]
    fn split_active_and_ended() {
        let (active, ended) = PollSummary::split(vec![poll("1", false), poll("2", true), poll("3", false)]);
        assert_eq!(active.iter().map(|p| p.event_id.as_str()).collect::<Vec<_>>(), ["1", "3"]);
        assert_eq!(ended.iter().map(|p| p.event_id.as_str()).collect::<Vec<_>>(), ["2"]);
    }
}

#[cfg(test)]
mod location_tests {
    use super::{osm_tile_url, parse_geo_uri, LiveBeacon};

    #[test]
    fn parses_geo_and_computes_osm_tile() {
        assert_eq!(parse_geo_uri("geo:51.5074,-0.1278;u=10"), Some((51.5074, -0.1278)));
        assert_eq!(parse_geo_uri("https://example.org"), None);
        assert_eq!(osm_tile_url(51.5074, -0.1278, 15), "https://tile.openstreetmap.org/15/16372/10896.png");
    }

    #[test]
    fn beacon_expiry_and_remaining() {
        let b = LiveBeacon {
            event_id: "$e".into(),
            sender: "@a:b".into(),
            own: true,
            description: "Walk".into(),
            timeout_ms: 900_000,
            started_ts: 1_000_000,
            live: true,
            last_lat: Some(51.5),
            last_lon: Some(-0.12),
        };
        assert!(b.is_active(1_300_000));
        assert_eq!(b.remaining_label(1_300_000), "10m left");
        assert!(!b.is_active(2_000_000));
    }
}
