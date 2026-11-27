//! Video playback isn't available on Android yet (GStreamer is desktop-only); the chat offers
//! to download videos instead.

use std::{path::Path, time::Duration};

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub struct VideoPlayer;

pub fn available() -> bool {
    false
}

pub fn first_frame(_path: &Path) -> Result<Frame, String> {
    Err("video isn't available on this platform".into())
}

impl VideoPlayer {
    pub fn open(_path: &Path) -> Result<Self, String> {
        Err("video playback isn't available on this platform".into())
    }
    pub fn play(&mut self) {}
    pub fn pause(&self) {}
    pub fn is_playing(&self) -> bool {
        false
    }
    pub fn position(&self) -> Duration {
        Duration::ZERO
    }
    pub fn duration(&self) -> Duration {
        Duration::ZERO
    }
    pub fn seek(&self, _fraction: f32) {}
    pub fn poll(&mut self) -> Option<String> {
        None
    }
    pub fn frame_since(&self, _seen: u64) -> Option<(u64, Frame)> {
        None
    }
}
