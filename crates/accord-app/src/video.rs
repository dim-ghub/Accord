//! Video playback through GStreamer: `playbin` decodes the file and plays its sound; its video
//! goes to an app sink as BGRA frames, which the UI draws as images.

use std::{
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;

/// One decoded picture: width, height and BGRA pixels (tightly packed).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub struct VideoPlayer {
    playbin: gst::Element,
    latest: Arc<Mutex<Option<Frame>>>,
    /// Counts frames, so the UI knows when there is a new one.
    count: Arc<AtomicU64>,
    ended: bool,
}

/// Whether GStreamer can start here.
pub fn available() -> bool {
    gst::init().is_ok() && gst::ElementFactory::find("playbin").is_some()
}

/// The first picture of a local video, for a thumbnail when the message has none. Blocks while
/// GStreamer prerolls (call it off the UI thread).
pub fn first_frame(path: &Path) -> Result<Frame, String> {
    gst::init().map_err(|e| e.to_string())?;
    let uri = gst::glib::filename_to_uri(path, None).map_err(|e| e.to_string())?;
    let caps = gst_video::VideoCapsBuilder::new().format(gst_video::VideoFormat::Bgra).build();
    let sink = gst_app::AppSink::builder().caps(&caps).build();
    let mute = gst::ElementFactory::make("fakesink").build().map_err(|e| e.to_string())?;
    let playbin = gst::ElementFactory::make("playbin")
        .property("uri", uri.as_str())
        .property("video-sink", &sink)
        .property("audio-sink", &mute)
        .build()
        .map_err(|e| e.to_string())?;
    playbin.set_state(gst::State::Paused).map_err(|e| e.to_string())?;
    let (res, _, _) = playbin.state(gst::ClockTime::from_seconds(10));
    let frame = res
        .map_err(|e| e.to_string())
        .and_then(|_| sink.pull_preroll().map_err(|e| e.to_string()))
        .and_then(|sample| sample_frame(&sample).ok_or_else(|| "no picture".to_owned()));
    let _ = playbin.set_state(gst::State::Null);
    frame
}

/// A decoded BGRA sample as a tightly packed frame.
fn sample_frame(sample: &gst::Sample) -> Option<Frame> {
    let buffer = sample.buffer()?;
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
    let (w, h) = (info.width(), info.height());
    let stride = info.stride()[0] as usize;
    let data = frame.plane_data(0).ok()?;
    let row = w as usize * 4;
    let mut bgra = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        bgra.extend_from_slice(&data[y * stride..y * stride + row]);
    }
    Some(Frame { width: w, height: h, bgra })
}

impl VideoPlayer {
    /// Open a local file, paused at the start.
    pub fn open(path: &Path) -> Result<Self, String> {
        gst::init().map_err(|e| e.to_string())?;
        let uri = gst::glib::filename_to_uri(path, None).map_err(|e| e.to_string())?;
        let caps = gst_video::VideoCapsBuilder::new().format(gst_video::VideoFormat::Bgra).build();
        let sink = gst_app::AppSink::builder().caps(&caps).max_buffers(2).drop(true).build();
        let latest: Arc<Mutex<Option<Frame>>> = Arc::default();
        let count = Arc::new(AtomicU64::new(0));
        let (l, n) = (latest.clone(), count.clone());
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let frame = sample_frame(&sample).ok_or(gst::FlowError::Error)?;
                    if let Ok(mut slot) = l.lock() {
                        *slot = Some(frame);
                    }
                    n.fetch_add(1, Ordering::Relaxed);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .property("video-sink", &sink)
            .build()
            .map_err(|e| e.to_string())?;
        playbin.set_state(gst::State::Paused).map_err(|e| e.to_string())?;
        Ok(Self { playbin, latest, count, ended: false })
    }

    pub fn play(&mut self) {
        if self.ended {
            self.seek(0.);
            self.ended = false;
        }
        let _ = self.playbin.set_state(gst::State::Playing);
    }

    pub fn pause(&self) {
        let _ = self.playbin.set_state(gst::State::Paused);
    }

    pub fn is_playing(&self) -> bool {
        self.playbin.current_state() == gst::State::Playing
    }

    pub fn position(&self) -> Duration {
        self.playbin.query_position::<gst::ClockTime>().map(|t| Duration::from_nanos(t.nseconds())).unwrap_or_default()
    }

    pub fn duration(&self) -> Duration {
        self.playbin.query_duration::<gst::ClockTime>().map(|t| Duration::from_nanos(t.nseconds())).unwrap_or_default()
    }

    /// Jump to `fraction` (0–1) of the video.
    pub fn seek(&self, fraction: f32) {
        let to = self.duration().mul_f32(fraction.clamp(0., 1.));
        let _ = self.playbin.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::ClockTime::from_nseconds(to.as_nanos() as u64),
        );
    }

    /// Handle messages from the pipeline: returns an error once if decoding failed. Marks the
    /// end so the next play starts over.
    pub fn poll(&mut self) -> Option<String> {
        let bus = self.playbin.bus()?;
        while let Some(msg) = bus.pop() {
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    self.ended = true;
                    let _ = self.playbin.set_state(gst::State::Paused);
                }
                gst::MessageView::Error(e) => return Some(e.error().to_string()),
                _ => {}
            }
        }
        None
    }

    /// The latest frame, if newer than `seen` (a frame count from a previous call).
    pub fn frame_since(&self, seen: u64) -> Option<(u64, Frame)> {
        let n = self.count.load(Ordering::Relaxed);
        if n == seen {
            return None;
        }
        let frame = self.latest.lock().ok()?.take()?;
        Some((n, frame))
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes a short test clip with GStreamer, then plays it and expects frames.
    #[test]
    fn decodes_frames() {
        if !available() {
            return;
        }
        let dir = std::env::temp_dir().join("accord-video-test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("clip.webm");
        let make = format!(
            "videotestsrc num-buffers=30 ! video/x-raw,width=160,height=120,framerate=30/1 ! vp8enc ! webmmux ! filesink location={}",
            file.display()
        );
        let Ok(pipe) = gst::parse::launch(&make) else { return };
        if pipe.set_state(gst::State::Playing).is_err() {
            return;
        }
        let bus = pipe.bus().unwrap();
        let _ =
            bus.timed_pop_filtered(gst::ClockTime::from_seconds(10), &[gst::MessageType::Eos, gst::MessageType::Error]);
        let _ = pipe.set_state(gst::State::Null);

        let mut p = VideoPlayer::open(&file).unwrap();
        p.play();
        let mut got = None;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(p.poll(), None);
            if let Some((_, f)) = p.frame_since(0) {
                got = Some(f);
                break;
            }
        }
        let f = got.expect("a frame");
        assert_eq!((f.width, f.height), (160, 120));
        assert_eq!(f.bgra.len(), 160 * 120 * 4);
        assert!(p.duration() > Duration::from_millis(800));
    }

    /// The first frame of a video (skipped unless `ACCORD_TEST_VIDEO` names a video file).
    #[test]
    fn grabs_first_frame() {
        let Ok(path) = std::env::var("ACCORD_TEST_VIDEO") else { return };
        let f = first_frame(std::path::Path::new(&path)).unwrap();
        assert!(f.width > 0 && f.height > 0);
        assert_eq!(f.bgra.len(), (f.width * f.height * 4) as usize);
    }
}
