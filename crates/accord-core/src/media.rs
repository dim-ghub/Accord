//! Authenticated media download (MSC3916) with the SDK's per-account media cache.

use matrix_sdk::{
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{events::room::MediaSource, OwnedMxcUri, UInt},
};

use crate::{account::Account, Error, Result};

impl Account {
    /// Fetch an `mxc://` URI. With `thumbnail = Some((w, h))` a server-side thumbnail is used.
    pub async fn media(&self, mxc: &str, thumbnail: Option<(u32, u32)>) -> Result<Vec<u8>> {
        let uri = OwnedMxcUri::from(mxc);
        if !uri.is_valid() {
            return Err(Error::Invalid(format!("not an mxc uri: {mxc}")));
        }
        let format = match thumbnail {
            Some((w, h)) => MediaFormat::Thumbnail(MediaThumbnailSettings::new(UInt::from(w), UInt::from(h))),
            None => MediaFormat::File,
        };
        let req = MediaRequestParameters { source: MediaSource::Plain(uri), format };
        Ok(self.client.media().get_media_content(&req, true).await?)
    }

    /// Fetch media described by a full `MediaSource` (handles encrypted attachments).
    pub async fn media_source(&self, source: MediaSource, thumbnail: Option<(u32, u32)>) -> Result<Vec<u8>> {
        let format = match thumbnail {
            Some((w, h)) => MediaFormat::Thumbnail(MediaThumbnailSettings::new(UInt::from(w), UInt::from(h))),
            None => MediaFormat::File,
        };
        Ok(self.client.media().get_media_content(&MediaRequestParameters { source, format }, true).await?)
    }
}
