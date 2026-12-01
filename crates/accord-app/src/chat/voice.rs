//! Audio in the conversation: an inline player (play/pause, waveform you can click to seek,
//! time) and recording voice messages from the composer.

use std::time::Duration;

use accord_core::{matrix_sdk::ruma::events::room::MediaSource, RoomKey};
use futures::channel::oneshot;
use gpui::{div, prelude::*, px, AnyElement, Context, SharedString, Window};
use gpui_kit_material::{prelude::*, tokens::typography::TypeRole};

use super::ChatView;
use crate::{audio::AudioOut, theme::*};

/// Bars drawn for a clip.
const BARS: usize = 40;

fn fmt_time(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// Resample bars to `n` (event waveforms come in any length).
fn fit(bars: &[f32], n: usize) -> Vec<f32> {
    if bars.is_empty() {
        return vec![0.12; n];
    }
    (0..n).map(|i| bars[i * bars.len() / n].clamp(0., 1.)).collect()
}

impl ChatView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_audio(
        &mut self,
        key: String,
        name: String,
        source: MediaSource,
        duration: Option<Duration>,
        waveform: Option<Vec<f32>>,
        voice: bool,
        room: &RoomKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let clip = self.clips.get(&key).cloned();
        let loading = matches!(clip, Some(None));
        let clip = clip.flatten();
        // A clip that played to its end goes back to the start.
        if cx.global::<AudioOut>().current.as_deref() == Some(key.as_str()) && cx.global::<AudioOut>().finished() {
            cx.global_mut::<AudioOut>().stop();
        }
        let out = cx.global::<AudioOut>();
        let playing = out.is_playing(&key);
        let pos = out.position(&key);
        if playing {
            window.request_animation_frame();
        }
        let total = clip.as_ref().map(|c| c.duration()).or(duration).unwrap_or_default();
        let progress = if total.is_zero() { 0. } else { (pos.as_secs_f32() / total.as_secs_f32()).clamp(0., 1.) };
        let bars = match (&waveform, &clip) {
            (Some(w), _) => fit(w, BARS),
            (None, Some(c)) => c.waveform(BARS),
            _ => vec![0.12; BARS],
        };
        let (k1, s1, r1) = (key.clone(), source.clone(), room.clone());
        let button = div()
            .id(SharedString::from(format!("play-{key}")))
            .accessible(gpui::Role::Button, if playing { "Pause" } else { "Play" })
            .size(px(40.))
            .flex_none()
            .rounded_full()
            .bg(c(PRIMARY))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(!crate::theme::IS_MOBILE, |d| d.hover(|s| s.opacity(0.9)))
            .on_click(
                cx.listener(move |this, _, _, cx| this.toggle_audio(k1.clone(), s1.clone(), r1.clone(), None, cx)),
            )
            .child(if loading {
                LoadingIndicator::new(SharedString::from(format!("audio-load-{key}")), "Loading").into_any_element()
            } else {
                icon(if playing { "pause" } else { "play_arrow" }, 24., ON_PRIMARY).into_any_element()
            });
        let mut wave = div().flex_1().min_w(px(0.)).h(px(32.)).flex().items_center().gap(px(2.));
        for (i, b) in bars.iter().enumerate() {
            let at = i as f32 / BARS as f32;
            let (k, s, r) = (key.clone(), source.clone(), room.clone());
            let k2 = key.clone();
            wave = wave.child(
                div()
                    .id(SharedString::from(format!("bar-{key}-{i}")))
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_audio(k.clone(), s.clone(), r.clone(), Some(at), cx)
                    }))
                    // Scrub: dragging across the waveform with the button held seeks as it goes.
                    .on_mouse_move(cx.listener(move |this, e: &gpui::MouseMoveEvent, _, cx| {
                        if e.pressed_button != Some(gpui::MouseButton::Left) {
                            return;
                        }
                        if this.scrub.as_ref() == Some(&(k2.clone(), i)) {
                            return;
                        }
                        this.scrub = Some((k2.clone(), i));
                        if let Some(Some(clip)) = this.clips.get(&k2).cloned() {
                            let to = clip.duration().mul_f32(at);
                            let _ = cx.global_mut::<AudioOut>().seek(k2.clone(), &clip, to);
                            cx.notify();
                        }
                    }))
                    .child(div().w_full().h(px((b * 28.).max(4.))).rounded_full().bg(if at < progress {
                        c(PRIMARY)
                    } else {
                        c(ON_VAR).opacity(0.45)
                    })),
            );
        }
        let shown_time = if playing || !pos.is_zero() { fmt_time(pos) } else { fmt_time(total) };
        // Speed: 1× → 1.5× → 2×, for every clip.
        let speed = cx.global::<AudioOut>().speed();
        let speed_chip = div()
            .id(SharedString::from(format!("speed-{key}")))
            .accessible(gpui::Role::Button, "Playback speed")
            .flex_none()
            .px(px(6.))
            .py(px(2.))
            .rounded_full()
            .bg(c(SURFACE_HIER))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| {
                let out = cx.global_mut::<AudioOut>();
                out.set_speed(crate::audio::next_speed(speed));
                cx.notify();
            }))
            .child(typo(div().text_color(c(ON_VAR)), TypeRole::LabelSmall).child(crate::audio::speed_label(speed)));
        let player = div()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(button)
            .child(wave)
            .child(typo(div().w(px(40.)).flex_none().text_color(c(ON_VAR)), TypeRole::LabelMedium).child(shown_time))
            .child(speed_chip);
        super::shaped(div(), self.body_shape.0)
            .w(px(320.))
            .px(px(12.))
            .py(px(10.))
            .bg(c(if self.body_shape.1 { PRIMARY_CONT } else { SURFACE_HI }))
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(!voice, |d| {
                d.child(
                    typo(div().px(px(4.)).truncate().text_color(c(ON)), TypeRole::LabelLarge)
                        .child(format!("🎵 {name}")),
                )
            })
            .child(player)
            .into_any_element()
    }

    /// Play, pause, resume, or seek to `seek` (0–1); downloads and decodes the clip the first time.
    fn toggle_audio(
        &mut self,
        key: String,
        source: MediaSource,
        room: RoomKey,
        seek: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        match self.clips.get(&key) {
            Some(Some(clip)) => {
                let clip = clip.clone();
                let out = cx.global_mut::<AudioOut>();
                let current = out.current.as_deref() == Some(key.as_str());
                let result = match seek {
                    // Seeking a clip that isn't playing starts it there.
                    Some(f) if current => out.seek(key, &clip, clip.duration().mul_f32(f)),
                    Some(f) => out.play(key, &clip, clip.duration().mul_f32(f)),
                    None if current && out.is_playing(&key) => {
                        out.pause();
                        Ok(())
                    }
                    None if current => {
                        out.resume();
                        Ok(())
                    }
                    None => out.play(key, &clip, Duration::ZERO),
                };
                if let Err(e) = result {
                    self.composer_notice = Some(format!("Couldn't play it: {e}"));
                }
            }
            Some(None) => {}
            None => {
                self.clips.insert(key.clone(), None);
                let (tx, rx) = oneshot::channel::<Result<crate::audio::Clip, String>>();
                let mgr = self.mgr.clone();
                self.rt.spawn(async move {
                    let res = match mgr.account(&room.account) {
                        Ok(a) => match a.media_source(source, None).await {
                            Ok(bytes) => tokio::task::spawn_blocking(move || crate::audio::decode(bytes))
                                .await
                                .unwrap_or_else(|e| Err(e.to_string())),
                            Err(e) => Err(e.to_string()),
                        },
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx.send(res);
                });
                cx.spawn(async move |this, cx| {
                    let res = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
                    let _ = this.update(cx, |this, cx| {
                        match res {
                            Ok(clip) => {
                                this.clips.insert(key.clone(), Some(clip.clone()));
                                let from = seek.map(|f| clip.duration().mul_f32(f)).unwrap_or_default();
                                if let Err(e) = cx.global_mut::<AudioOut>().play(key, &clip, from) {
                                    this.composer_notice = Some(format!("Couldn't play it: {e}"));
                                }
                            }
                            Err(e) => {
                                this.clips.remove(&key);
                                this.composer_notice = Some(format!("Couldn't load the audio: {e}"));
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    // ---- recording ---------------------------------------------------------------------------

    pub(super) fn start_recording(&mut self, cx: &mut Context<Self>) {
        match crate::audio::Recorder::start() {
            Ok(rec) => {
                self.recording = Some(rec);
                // Redraw the timer and level meter while recording.
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_millis(100)).await;
                    let going = this
                        .update(cx, |this, cx| {
                            cx.notify();
                            this.recording.is_some()
                        })
                        .unwrap_or(false);
                    if !going {
                        break;
                    }
                })
                .detach();
            }
            Err(e) => self.composer_notice = Some(format!("Couldn't open the microphone: {e}")),
        }
        cx.notify();
    }

    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        cx.notify();
    }

    /// Stop, encode and send the recording.
    pub(super) fn send_recording(&mut self, cx: &mut Context<Self>) {
        let Some(rec) = self.recording.take() else { return };
        let p = crate::prefs::Prefs::get(cx);
        let processing = (p.noise_suppression, p.auto_gain);
        let src = self.send_target();
        let Some(tl) = self.sources[src].timeline.clone() else { return };
        let tx = self.notice_tx.clone();
        self.rt.spawn(async move {
            let encoded = tokio::task::spawn_blocking(move || {
                let samples = rec.finish()?;
                let samples = crate::audio::process_voice(&samples, processing.0, processing.1);
                if samples.len() < 48_000 / 2 {
                    return Err("too short".to_owned());
                }
                let duration = Duration::from_secs_f64(samples.len() as f64 / 48_000.);
                let waveform = crate::audio::waveform(&samples, 64);
                Ok((crate::audio::encode_voice(&samples)?, duration, waveform))
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let res = match encoded {
                Ok((bytes, duration, waveform)) => {
                    tl.send_voice(bytes, duration, waveform).await.map_err(|e| e.to_string())
                }
                Err(e) => Err(e),
            };
            if let Err(e) = res {
                let _ = tx.unbounded_send(format!("Voice message not sent: {e}"));
            }
        });
        cx.notify();
    }

    /// The composer while recording: a red dot, the time, a live level meter and cancel.
    pub(super) fn render_recording(&self, rec: &crate::audio::Recorder, cx: &mut Context<Self>) -> AnyElement {
        let elapsed = rec.elapsed();
        let level = rec.level();
        let paused = rec.is_paused();
        let blink = paused || (rec.started.elapsed().as_millis() / 500).is_multiple_of(2);
        div()
            .h(px(48.))
            .px(px(8.))
            .rounded(px(24.))
            .bg(c(SURFACE_HI))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                IconButton::new("record-cancel", sym("delete"), "Discard")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_recording(cx))),
            )
            .child(div().size(px(10.)).rounded_full().bg(c(if paused { ON_VAR } else { DANGER })).opacity(if blink { 1. } else { 0.3 }))
            .child(typo(div().w(px(44.)).text_color(c(ON)), TypeRole::LabelLarge).child(fmt_time(elapsed)))
            .child(div().flex_1().min_w(px(0.)).child(
                LinearProgress::new("record-level", tr("Microphone level")).value(Some(level.sqrt().clamp(0., 1.))),
            ))
            .child(
                IconButton::new(
                    "record-pause",
                    sym(if paused { "mic" } else { "pause" }),
                    if paused { "Resume recording" } else { "Pause recording" },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(rec) = this.recording.as_mut() {
                        if rec.is_paused() {
                            rec.resume();
                        } else {
                            rec.pause();
                        }
                    }
                    cx.notify();
                })),
            )
            .child(
                typo(div().pr(px(8.)).text_color(c(ON_VAR)), TypeRole::BodySmall).child(tr(if paused {
                    "Paused… send with the arrow"
                } else {
                    "Recording… send with the arrow"
                })),
            )
            .into_any_element()
    }
}

// ---- video ------------------------------------------------------------------------------------

/// The video viewer: the player once the file is here, and the frame on screen.
pub(super) struct VideoView {
    name: String,
    source: MediaSource,
    room: RoomKey,
    player: Option<crate::video::VideoPlayer>,
    image: Option<std::sync::Arc<gpui::RenderImage>>,
    seen: u64,
    error: Option<String>,
    /// The seek bar (0–1000); follows playback unless being dragged.
    seek: gpui::Entity<gpui_kit::base::slider::SliderState>,
    scrubbing: bool,
    _seek_sub: gpui::Subscription,
}

impl ChatView {
    /// A video in the timeline: its thumbnail (or a dark frame), a play button and its length.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_video_tile(
        &mut self,
        key: String,
        name: String,
        source: MediaSource,
        thumb: Option<MediaSource>,
        w: f32,
        h: f32,
        duration: Option<Duration>,
        room: &RoomKey,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let scale = (420. / w).min(320. / h).min(1.);
        let (dw, dh) = ((w * scale).max(160.), (h * scale).max(100.));
        let thumb_key = format!("{key}-thumb");
        if let Some(t) = thumb.clone() {
            self.load_image(thumb_key.clone(), t, None, room.clone(), cx);
        }
        let image = match self.images.get(&thumb_key) {
            Some(super::ImageSlot::Ready(i)) => Some(i.clone()),
            _ => None,
        };
        // No thumbnail from the sender (common for bridged videos), or it wouldn't load: use
        // the video's first frame.
        let no_thumb = thumb.is_none() || matches!(self.images.get(&thumb_key), Some(super::ImageSlot::Failed));
        if no_thumb && crate::video::available() && !self.video_frames.contains_key(&key) {
            self.grab_first_frame(key.clone(), source.clone(), room.clone(), cx);
        }
        let first_frame = self.video_frames.get(&key).cloned().flatten();
        let corners = self.body_shape.0;
        let (n, s, r) = (name.clone(), source.clone(), room.clone());
        div()
            .id(SharedString::from(format!("video-{key}")))
            .accessible(gpui::Role::Button, format!("Play video {name}"))
            .relative()
            .w(px(dw))
            .h(px(dh))
            .map(|d| super::shaped(d, self.body_shape.0))
            .overflow_hidden()
            .bg(gpui::rgb(0x111111))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open_video(n.clone(), s.clone(), r.clone(), cx)))
            // Images aren't clipped by their parent's corners: round them too.
            .map(|d| match (image, first_frame) {
                (Some(i), _) => d.child(super::shaped(gpui::img(i).w(px(dw)).h(px(dh)), corners)),
                (None, Some(f)) => {
                    d.child(super::shaped(gpui::img(gpui::ImageSource::Render(f)).w(px(dw)).h(px(dh)), corners))
                }
                _ => d,
            })
            .child(
                div().absolute().inset_0().flex().items_center().justify_center().child(
                    div()
                        .size(px(56.))
                        .rounded_full()
                        .bg(gpui::rgba(0x000000aa))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon("play_arrow", 36., ColorRole::ON_PRIMARY_FIXED)),
                ),
            )
            .children(duration.map(|d| {
                div()
                    .absolute()
                    .bottom(px(8.))
                    .right(px(8.))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(gpui::rgba(0x000000aa))
                    .text_color(gpui::white())
                    .text_size(px(12.))
                    .child(fmt_time(d))
            }))
            .into_any_element()
    }

    /// Download a video (once; kept in the temp folder) and decode its first frame for the tile.
    fn grab_first_frame(&mut self, key: String, source: MediaSource, room: RoomKey, cx: &mut Context<Self>) {
        self.video_frames.insert(key.clone(), None);
        let (tx, rx) = oneshot::channel::<Result<crate::video::Frame, String>>();
        let mgr = self.mgr.clone();
        self.rt.spawn(async move {
            let res = async {
                let path = download_video(&mgr, &room, source).await?;
                tokio::task::spawn_blocking(move || crate::video::first_frame(&path))
                    .await
                    .map_err(|e| e.to_string())?
            }
            .await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(f)) = rx.await else { return };
            let Some(buf) = image::RgbaImage::from_raw(f.width, f.height, f.bgra) else { return };
            let render = std::sync::Arc::new(gpui::RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]));
            let _ = this.update(cx, |this, cx| {
                this.video_frames.insert(key, Some(render));
                cx.notify();
            });
        })
        .detach();
    }

    fn open_video(&mut self, name: String, source: MediaSource, room: RoomKey, cx: &mut Context<Self>) {
        // Without GStreamer, the system's player.
        if !crate::video::available() {
            self.save_file(name, source, room);
            return;
        }
        cx.global_mut::<AudioOut>().pause();
        use gpui_kit::base::slider::{SliderEvent, SliderState, SliderValue};
        let seek = cx.new(|_| SliderState::new().min(0.).max(1000.).step(1.).default_value(0.));
        let seek_sub = cx.subscribe(&seek, |this, _, ev: &SliderEvent, cx| {
            let Some(v) = this.video.as_mut() else { return };
            match ev {
                SliderEvent::Change(_) => v.scrubbing = true,
                SliderEvent::Release(value) => {
                    v.scrubbing = false;
                    if let (Some(p), SliderValue::Single(x)) = (&v.player, value) {
                        p.seek(x / 1000.);
                    }
                }
            }
            cx.notify();
        });
        self.video = Some(VideoView {
            name,
            source: source.clone(),
            room: room.clone(),
            player: None,
            image: None,
            seen: 0,
            error: None,
            seek,
            scrubbing: false,
            _seek_sub: seek_sub,
        });
        let (tx, rx) = oneshot::channel::<Result<std::path::PathBuf, String>>();
        let mgr = self.mgr.clone();
        self.rt.spawn(async move {
            let res = download_video(&mgr, &room, source).await;
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let res = rx.await.unwrap_or_else(|_| Err("cancelled".into()));
            let _ = this.update(cx, |this, cx| {
                let Some(v) = &mut this.video else { return };
                match res.and_then(|p| crate::video::VideoPlayer::open(&p)) {
                    Ok(mut p) => {
                        p.play();
                        v.player = Some(p);
                    }
                    Err(e) => v.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn close_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.video.take() {
            if let Some(img) = v.image {
                let _ = window.drop_image(img);
            }
        }
        cx.notify();
    }

    pub(super) fn render_video_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let v = self.video.as_mut()?;
        // New frame → new image (the old one leaves the GPU).
        if let Some(p) = &mut v.player {
            if let Some(err) = p.poll() {
                v.error = Some(err);
            }
            if let Some((n, f)) = p.frame_since(v.seen) {
                v.seen = n;
                if let Some(buf) = image::RgbaImage::from_raw(f.width, f.height, f.bgra) {
                    let new = std::sync::Arc::new(gpui::RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]));
                    if let Some(old) = v.image.replace(new) {
                        let _ = window.drop_image(old);
                    }
                }
            }
            window.request_animation_frame();
        }
        let (playing, pos, total) = match &v.player {
            Some(p) => (p.is_playing(), p.position(), p.duration()),
            None => (false, Duration::ZERO, Duration::ZERO),
        };
        let progress = if total.is_zero() { 0. } else { (pos.as_secs_f32() / total.as_secs_f32()).clamp(0., 1.) };
        let (name, source, room) = (v.name.clone(), v.source.clone(), v.room.clone());
        let picture: AnyElement = match (&v.image, &v.error) {
            (_, Some(e)) => typo(div().text_color(gpui::white()), TypeRole::BodyLarge)
                .child(format!("Couldn't play this video: {e}"))
                .into_any_element(),
            (Some(img), None) => gpui::img(gpui::ImageSource::Render(img.clone()))
                .max_w_full()
                .max_h(gpui::relative(0.8))
                .object_fit(gpui::ObjectFit::Contain)
                .into_any_element(),
            (None, None) => LoadingIndicator::new("video-loading", "Loading").into_any_element(),
        };
        // The kit's slider, following playback unless it's being dragged.
        let state = v.seek.clone();
        if !v.scrubbing {
            let target = progress * 1000.;
            let current = match state.read(cx).value() {
                gpui_kit::base::slider::SliderValue::Single(x) => x,
                _ => 0.,
            };
            if (current - target).abs() > 0.5 {
                state.update(cx, |s, cx| s.set_value(target, window, cx));
            }
        }
        let seek = div()
            .flex_1()
            .min_w(px(0.))
            .child(MaterialSlider::new(&state, tr("Seek")).id("video-seek").size(SliderSize::XSmall));
        let controls = div()
            .id("video-controls")
            .w(px(640.))
            .max_w_full()
            .px(px(8.))
            .py(px(4.))
            .rounded_full()
            .bg(gpui::rgba(0x202020ee))
            .flex()
            .items_center()
            .gap(px(12.))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                IconButton::new(
                    "video-play",
                    sym(if playing { "pause" } else { "play_arrow" }),
                    if playing { "Pause" } else { "Play" },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = this.video.as_mut().and_then(|v| v.player.as_mut()) {
                        if p.is_playing() {
                            p.pause();
                        } else {
                            p.play();
                        }
                    }
                    cx.notify();
                })),
            )
            .child(seek)
            .child(typo(div().text_color(gpui::white()), TypeRole::LabelMedium).child(format!(
                "{} / {}",
                fmt_time(pos),
                fmt_time(total)
            )))
            .child(IconButton::new("video-save", sym("download"), "Save").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.save_file(name.clone(), source.clone(), room.clone());
                    cx.stop_propagation();
                },
            )))
            .child(
                IconButton::new("video-close", sym("close"), "Close")
                    .on_click(cx.listener(|this, _, window, cx| this.close_video(window, cx))),
            );
        Some(
            crate::theme::enter_overlay(
                div()
                    .id("video-viewer")
                    .absolute()
                    .inset_0()
                    .bg(gpui::rgba(0x000000e6))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(16.))
                    .p(px(24.))
                    .on_click(cx.listener(|this, _, window, cx| this.close_video(window, cx)))
                    .child(
                        div().on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(picture),
                    )
                    .child(controls),
                "video-viewer",
                0.,
            )
            .into_any_element(),
        )
    }
}

/// A quick content hash for naming the temporary file.
fn seahash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.len().hash(&mut h);
    bytes[..bytes.len().min(65_536)].hash(&mut h);
    h.finish()
}

/// A video's bytes in a file of the temp folder (GStreamer reads files), named by content.
async fn download_video(
    mgr: &std::sync::Arc<accord_core::AccountManager>,
    room: &RoomKey,
    source: MediaSource,
) -> Result<std::path::PathBuf, String> {
    let a = mgr.account(&room.account).map_err(|e| e.to_string())?;
    let bytes = a.media_source(source, None).await.map_err(|e| e.to_string())?;
    let dir = std::env::temp_dir().join("accord-video");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{:x}", seahash(&bytes)));
    if !path.exists() {
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    }
    Ok(path)
}
