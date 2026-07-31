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
