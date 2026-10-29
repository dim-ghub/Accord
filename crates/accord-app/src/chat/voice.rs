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
            .size(px(40.))
            .flex_none()
            .rounded_full()
            .bg(c(PRIMARY))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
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
                    .child(div().w_full().h(px((b * 28.).max(4.))).rounded_full().bg(if at < progress {
                        c(PRIMARY)
                    } else {
                        c(ON_VAR).opacity(0.45)
                    })),
            );
        }
        let shown_time = if playing || !pos.is_zero() { fmt_time(pos) } else { fmt_time(total) };
        let player =
            div().flex().items_center().gap(px(12.)).child(button).child(wave).child(
                typo(div().w(px(40.)).flex_none().text_color(c(ON_VAR)), TypeRole::LabelMedium).child(shown_time),
            );
        div()
            .mt(px(4.))
            .w(px(320.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(20.))
            .bg(c(SURFACE_HI))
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
        let src = self.send_target();
        let Some(tl) = self.sources[src].timeline.clone() else { return };
        let tx = self.notice_tx.clone();
        self.rt.spawn(async move {
            let encoded = tokio::task::spawn_blocking(move || {
                let samples = rec.finish()?;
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
        let elapsed = rec.started.elapsed();
        let level = rec.level();
        let blink = (elapsed.as_millis() / 500).is_multiple_of(2);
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
            .child(div().size(px(10.)).rounded_full().bg(c(DANGER)).opacity(if blink { 1. } else { 0.3 }))
            .child(typo(div().w(px(44.)).text_color(c(ON)), TypeRole::LabelLarge).child(fmt_time(elapsed)))
            .child(
                div().flex_1().h(px(6.)).rounded_full().bg(c(SURFACE_HIER)).child(
                    div().h_full().rounded_full().bg(c(PRIMARY)).w(gpui::relative(level.sqrt().clamp(0.02, 1.))),
                ),
            )
            .child(
                typo(div().pr(px(8.)).text_color(c(ON_VAR)), TypeRole::BodySmall)
                    .child("Recording… send with the arrow"),
            )
            .into_any_element()
    }
}
