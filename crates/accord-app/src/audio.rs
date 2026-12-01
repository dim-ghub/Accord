//! Audio: decoding (Ogg Opus through libopus, everything else through Symphonia), playing one
//! clip at a time, and recording voice messages (Ogg Opus, 48 kHz mono, as Element sends them).

use std::{
    io::Cursor,
    num::NonZero,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use gpui::Global;

/// Decoded audio: interleaved samples.
#[derive(Clone)]
pub struct Clip {
    pub samples: Arc<[f32]>,
    pub channels: u16,
    pub rate: u32,
}

impl Clip {
    pub fn duration(&self) -> Duration {
        let frames = self.samples.len() as f64 / self.channels.max(1) as f64;
        Duration::from_secs_f64(frames / self.rate.max(1) as f64)
    }

    /// `n` bars from 0 to 1: the loudest sample in each slice, scaled so the loudest bar is 1.
    pub fn waveform(&self, n: usize) -> Vec<f32> {
        waveform(&self.samples, n)
    }
}

/// `n` bars (0–1) for `samples`.
pub fn waveform(samples: &[f32], n: usize) -> Vec<f32> {
    if samples.is_empty() || n == 0 {
        return vec![0.; n];
    }
    let per = samples.len().div_ceil(n).max(1);
    let bars: Vec<f32> = samples
        .chunks(per)
        .map(|c| c.iter().fold(0f32, |m, s| m.max(s.abs())))
        .chain(std::iter::repeat(0.))
        .take(n)
        .collect();
    let max = bars.iter().cloned().fold(0f32, f32::max).max(1e-4);
    bars.into_iter().map(|b| (b / max).sqrt().clamp(0., 1.)).collect()
}

fn is_ogg_opus(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS") && bytes.windows(8).take(200).any(|w| w == b"OpusHead")
}

/// Decode any supported file (Ogg Opus, MP3, AAC/M4A, FLAC, Vorbis, WAV).
pub fn decode(bytes: Vec<u8>) -> Result<Clip, String> {
    if is_ogg_opus(&bytes) {
        return decode_opus(&bytes);
    }
    let dec = rodio::Decoder::try_from(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    use rodio::Source;
    let (channels, rate) = (dec.channels().get(), dec.sample_rate().get());
    let samples: Vec<f32> = dec.collect();
    Ok(Clip { samples: samples.into(), channels, rate })
}

fn decode_opus(bytes: &[u8]) -> Result<Clip, String> {
    let mut reader = ogg::PacketReader::new(Cursor::new(bytes));
    let head = reader.read_packet().map_err(|e| e.to_string())?.ok_or("empty file")?;
    if !head.data.starts_with(b"OpusHead") || head.data.len() < 19 {
        return Err("not an Opus stream".into());
    }
    let channels = head.data[9].clamp(1, 2);
    let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]) as usize;
    let mut decoder =
        opus::Decoder::new(48_000, if channels == 1 { opus::Channels::Mono } else { opus::Channels::Stereo })
            .map_err(|e| e.to_string())?;
    let mut out: Vec<f32> = Vec::new();
    let mut buf = vec![0f32; 5760 * channels as usize];
    while let Ok(Some(p)) = reader.read_packet() {
        if p.data.starts_with(b"OpusTags") {
            continue;
        }
        if let Ok(n) = decoder.decode_float(&p.data, &mut buf, false) {
            out.extend_from_slice(&buf[..n * channels as usize]);
        }
    }
    let skip = (pre_skip * channels as usize).min(out.len());
    out.drain(..skip);
    Ok(Clip { samples: out.into(), channels: channels as u16, rate: 48_000 })
}

/// Mix to mono and resample to 48 kHz (linear; fine for speech).
pub fn to_48k_mono(samples: &[f32], channels: u16, rate: u32) -> Vec<f32> {
    let ch = channels.max(1) as usize;
    let mono: Vec<f32> = samples.chunks(ch).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
    if rate == 48_000 || mono.is_empty() {
        return mono;
    }
    let ratio = rate as f64 / 48_000.;
    let len = (mono.len() as f64 / ratio) as usize;
    (0..len)
        .map(|i| {
            let pos = i as f64 * ratio;
            let (j, t) = (pos as usize, (pos.fract()) as f32);
            let a = mono[j.min(mono.len() - 1)];
            let b = mono[(j + 1).min(mono.len() - 1)];
            a + (b - a) * t
        })
        .collect()
}

/// Encode 48 kHz mono samples as Ogg Opus (20 ms frames, voice tuning).
pub fn encode_voice(samples: &[f32]) -> Result<Vec<u8>, String> {
    use ogg::writing::PacketWriteEndInfo as End;
    const FRAME: usize = 960;
    const SERIAL: u32 = 0x4163_6364;
    let mut enc =
        opus::Encoder::new(48_000, opus::Channels::Mono, opus::Application::Voip).map_err(|e| e.to_string())?;
    let _ = enc.set_bitrate(opus::Bitrate::Bits(32_000));
    let pre_skip = enc.get_lookahead().unwrap_or(312).max(0) as u16;
    let mut w = ogg::PacketWriter::new(Vec::new());
    let mut head = b"OpusHead".to_vec();
    head.push(1); // version
    head.push(1); // channels
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // gain
    head.push(0); // mapping family
    w.write_packet(head, SERIAL, End::EndPage, 0).map_err(|e| e.to_string())?;
    let mut tags = b"OpusTags".to_vec();
    let vendor = b"Accord";
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    w.write_packet(tags, SERIAL, End::EndPage, 0).map_err(|e| e.to_string())?;
    let frames = samples.len().div_ceil(FRAME).max(1);
    let mut out = vec![0u8; 4000];
    for i in 0..frames {
        let mut frame = [0f32; FRAME];
        let start = i * FRAME;
        let end = (start + FRAME).min(samples.len());
        if start < end {
            frame[..end - start].copy_from_slice(&samples[start..end]);
        }
        let n = enc.encode_float(&frame, &mut out).map_err(|e| e.to_string())?;
        let granule = pre_skip as u64 + ((i + 1) * FRAME).min(samples.len().max(1)) as u64;
        let end_info = if i + 1 == frames { End::EndStream } else { End::NormalPacket };
        w.write_packet(out[..n].to_vec(), SERIAL, end_info, granule).map_err(|e| e.to_string())?;
    }
    Ok(w.into_inner())
}

// ---- devices and processing ---------------------------------------------------------------

/// Microphone and speaker chosen in Settings (`None`: the system's default).
static INPUT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_input_device(name: Option<String>) {
    if let Ok(mut i) = INPUT.lock() {
        *i = name;
    }
}

/// The microphones the system offers, by name.
pub fn input_names() -> Vec<String> {
    rodio::microphone::available_inputs().map(|v| v.iter().map(|i| i.to_string()).collect()).unwrap_or_default()
}

/// The speakers / headphones the system offers, by name.
pub fn output_names() -> Vec<String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    rodio::cpal::default_host()
        .output_devices()
        .map(|d| d.filter_map(|d| d.description().ok().map(|d| d.name().to_owned())).collect())
        .unwrap_or_default()
}

fn output_device(name: &str) -> Option<rodio::cpal::Device> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    rodio::cpal::default_host()
        .output_devices()
        .ok()?
        .find(|d| d.description().ok().is_some_and(|x| x.name() == name))
}

/// Voice-message clean-up: a noise gate (quiet stretches below twice the noise floor are
/// softened) and automatic gain (peak brought to about −1 dBFS, at most ×8). 48 kHz mono.
pub fn process_voice(samples: &[f32], noise_suppression: bool, auto_gain: bool) -> Vec<f32> {
    let mut out = samples.to_vec();
    const FRAME: usize = 480; // 10 ms
    if noise_suppression && out.len() >= FRAME * 10 {
        let rms: Vec<f32> = out
            .chunks(FRAME)
            .map(|c| (c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32).sqrt())
            .collect();
        let mut sorted = rms.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let floor = sorted[sorted.len() / 10].max(1e-4);
        for (chunk, level) in out.chunks_mut(FRAME).zip(rms) {
            if level < floor * 2. {
                for x in chunk.iter_mut() {
                    *x *= 0.15;
                }
            }
        }
    }
    if auto_gain {
        let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        if peak > 1e-4 {
            let gain = (0.89 / peak).min(8.);
            for x in out.iter_mut() {
                *x = (*x * gain).clamp(-1., 1.);
            }
        }
    }
    out
}

// ---- playback -------------------------------------------------------------------------------

/// The speaker: one clip at a time, identified by a key (the message).
#[derive(Default)]
pub struct AudioOut {
    sink: Option<rodio::MixerDeviceSink>,
    player: Option<rodio::Player>,
    /// The speaker chosen in Settings (`None`: the default one).
    output: Option<String>,
    /// The message playing (or paused).
    pub current: Option<String>,
    duration: Duration,
    /// Where in the clip playback started (positions count from there).
    offset: Duration,
    /// Time played since `offset`, up to the last pause; and when the current run started.
    /// (Wall-clock rather than samples taken by the device, which come in uneven chunks.)
    played: Duration,
    running_since: Option<Instant>,
    /// Playback speed (1×, 1.5× or 2×), kept across clips.
    speed: f32,
}

impl Global for AudioOut {}

/// The playback speeds the speed chip cycles through.
pub const SPEEDS: [f32; 3] = [1.0, 1.5, 2.0];

/// The speed after `s` (1× → 1.5× → 2× → 1×).
pub fn next_speed(s: f32) -> f32 {
    let i = SPEEDS.iter().position(|x| (x - s).abs() < 0.01).unwrap_or(0);
    SPEEDS[(i + 1) % SPEEDS.len()]
}

/// "1×", "1.5×", "2×".
pub fn speed_label(s: f32) -> String {
    if (s.fract()).abs() < 0.01 {
        format!("{}×", s as u32)
    } else {
        format!("{s:.1}×")
    }
}

impl AudioOut {
    /// Play through `name` from now on (`None`: the system's default).
    pub fn set_output(&mut self, name: Option<String>) {
        if self.output != name {
            self.stop();
            self.sink = None;
            self.output = name;
        }
    }

    fn ensure_sink(&mut self) -> Result<&rodio::MixerDeviceSink, String> {
        if self.sink.is_none() {
            let chosen = self
                .output
                .as_deref()
                .and_then(output_device)
                .and_then(|d| rodio::DeviceSinkBuilder::from_device(d).ok())
                .and_then(|b| b.open_stream().ok());
            let mut sink = match chosen {
                Some(s) => s,
                None => rodio::DeviceSinkBuilder::open_default_sink().map_err(|e| e.to_string())?,
            };
            sink.log_on_drop(false);
            self.sink = Some(sink);
        }
        Ok(self.sink.as_ref().expect("just set"))
    }

    /// Play `clip` for `key`, starting at `from`.
    pub fn play(&mut self, key: String, clip: &Clip, from: Duration) -> Result<(), String> {
        self.stop();
        let sink = self.ensure_sink()?;
        let player = rodio::Player::connect_new(sink.mixer());
        let channels = NonZero::new(clip.channels.max(1)).expect("non-zero");
        let rate = NonZero::new(clip.rate.max(1)).expect("non-zero");
        let start = ((from.as_secs_f64() * clip.rate as f64) as usize * clip.channels as usize).min(clip.samples.len());
        let data: Vec<rodio::Sample> = clip.samples[start..].iter().map(|s| *s as rodio::Sample).collect();
        player.append(rodio::buffer::SamplesBuffer::new(channels, rate, data));
        player.set_speed(self.speed());
        self.player = Some(player);
        self.current = Some(key);
        self.duration = clip.duration();
        // Position counts from where we started.
        self.offset = from;
        self.played = Duration::ZERO;
        self.running_since = Some(Instant::now());
        Ok(())
    }

    pub fn pause(&mut self) {
        if let Some(p) = &self.player {
            p.pause();
        }
        if let Some(t) = self.running_since.take() {
            self.played += t.elapsed().mul_f32(self.speed());
        }
    }

    /// The playback speed (1× until changed).
    pub fn speed(&self) -> f32 {
        if self.speed > 0. {
            self.speed
        } else {
            1.
        }
    }

    /// Change the speed, also for the clip playing now.
    pub fn set_speed(&mut self, speed: f32) {
        // Bank the time played at the old speed before switching.
        if let Some(t) = self.running_since.take() {
            self.played += t.elapsed().mul_f32(self.speed());
            self.running_since = Some(Instant::now());
        }
        self.speed = speed;
        if let Some(p) = &self.player {
            p.set_speed(speed);
        }
    }

    /// Jump to `to` in `clip` (the one for `key`), staying paused if it was paused.
    pub fn seek(&mut self, key: String, clip: &Clip, to: Duration) -> Result<(), String> {
        let was_paused = self.current.as_deref() == Some(key.as_str()) && self.running_since.is_none();
        self.play(key, clip, to)?;
        if was_paused {
            self.pause();
        }
        Ok(())
    }

    pub fn resume(&mut self) {
        if let Some(p) = &self.player {
            p.play();
            self.running_since.get_or_insert_with(Instant::now);
        }
    }

    pub fn stop(&mut self) {
        if let Some(p) = self.player.take() {
            p.stop();
        }
        self.current = None;
        self.running_since = None;
    }

    fn elapsed(&self) -> Duration {
        self.offset + self.played + self.running_since.map(|t| t.elapsed().mul_f32(self.speed())).unwrap_or_default()
    }

    pub fn is_playing(&self, key: &str) -> bool {
        self.current.as_deref() == Some(key) && self.running_since.is_some() && !self.finished()
    }

    /// Where the clip for `key` is (zero when it isn't the current one).
    pub fn position(&self, key: &str) -> Duration {
        match &self.current {
            Some(k) if k == key => self.elapsed().min(self.duration),
            _ => Duration::ZERO,
        }
    }

    /// The current clip played to its end.
    pub fn finished(&self) -> bool {
        self.player.is_some() && (self.elapsed() >= self.duration || self.player.as_ref().is_some_and(|p| p.empty()))
    }
}

// ---- recording ------------------------------------------------------------------------------

/// Samples, channels and sample rate, or why recording failed.
type RecordResult = Result<(Vec<f32>, u16, u32), String>;

/// A voice message being recorded.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    /// While set, the microphone keeps running but its samples are dropped.
    paused: Arc<AtomicBool>,
    paused_total: Duration,
    paused_since: Option<Instant>,
    /// The latest input level (0–1, as f32 bits), for the live meter.
    level: Arc<AtomicU32>,
    thread: Option<std::thread::JoinHandle<RecordResult>>,
    pub started: Instant,
}

impl Recorder {
    /// Open the default microphone and start recording.
    pub fn start() -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (s, l, pz) = (stop.clone(), level.clone(), paused.clone());
        let wanted = INPUT.lock().ok().and_then(|i| i.clone());
        let thread = std::thread::spawn(move || {
            let builder = rodio::microphone::MicrophoneBuilder::new();
            // The microphone chosen in Settings, else the default one.
            let chosen = wanted
                .and_then(|w| rodio::microphone::available_inputs().ok()?.into_iter().find(|i| i.to_string() == w))
                .and_then(|i| builder.device(i).ok());
            let mic = match chosen {
                Some(b) => Ok(b),
                None => builder.default_device(),
            }
                .and_then(|b| b.default_config())
                .map_err(|e| e.to_string())
                .and_then(|b| b.open_stream().map_err(|e| e.to_string()));
            let mut mic = match mic {
                Ok(m) => {
                    let _ = ready_tx.send(Ok(()));
                    m
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.clone()));
                    return Err(e);
                }
            };
            let (channels, rate) = (mic.config().channel_count.get(), mic.config().sample_rate.get());
            let mut out = Vec::new();
            let mut peak = 0f32;
            let mut n = 0usize;
            while !s.load(Ordering::Relaxed) {
                let Some(x) = mic.next() else { break };
                if pz.load(Ordering::Relaxed) {
                    // Paused: keep draining the device, keep nothing.
                    continue;
                }
                out.push(x);
                peak = peak.max(x.abs());
                n += 1;
                if n >= (rate as usize / 20).max(1) {
                    l.store(peak.min(1.).to_bits(), Ordering::Relaxed);
                    peak = 0.;
                    n = 0;
                }
            }
            Ok((out, channels, rate))
        });
        ready_rx.recv().map_err(|e| e.to_string())??;
        Ok(Self {
            stop,
            paused,
            paused_total: Duration::ZERO,
            paused_since: None,
            level,
            thread: Some(thread),
            started: Instant::now(),
        })
    }

    /// Pause recording (the time and level meter stop too).
    pub fn pause(&mut self) {
        if self.paused_since.is_none() {
            self.paused.store(true, Ordering::Relaxed);
            self.paused_since = Some(Instant::now());
            self.level.store(0f32.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn resume(&mut self) {
        if let Some(t) = self.paused_since.take() {
            self.paused_total += t.elapsed();
            self.paused.store(false, Ordering::Relaxed);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_since.is_some()
    }

    /// How long has been recorded (pauses excluded).
    pub fn elapsed(&self) -> Duration {
        let paused = self.paused_total + self.paused_since.map(|t| t.elapsed()).unwrap_or_default();
        self.started.elapsed().saturating_sub(paused)
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Stop and return the recording as 48 kHz mono.
    pub fn finish(mut self) -> Result<Vec<f32>, String> {
        self.stop.store(true, Ordering::Relaxed);
        let (samples, channels, rate) =
            self.thread.take().ok_or("not recording")?.join().map_err(|_| "recorder crashed".to_owned())??;
        Ok(to_48k_mono(&samples, channels, rate))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_processing() {
        // Quiet hiss, then speech at a low level.
        let mut s: Vec<f32> = (0..4800).map(|i| if i % 2 == 0 { 0.002 } else { -0.002 }).collect();
        s.extend((0..4800).map(|i| (i as f32 * 0.05).sin() * 0.2));
        let out = process_voice(&s, true, true);
        let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!((peak - 0.89).abs() < 0.02, "normalised: {peak}");
        // The hiss is gated relative to the speech.
        let hiss = out[..4800].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(hiss < 0.02, "gated: {hiss}");
        assert_eq!(process_voice(&s, false, false), s);
    }

    #[test]
    fn speeds_cycle() {
        assert_eq!(next_speed(1.0), 1.5);
        assert_eq!(next_speed(1.5), 2.0);
        assert_eq!(next_speed(2.0), 1.0);
        assert_eq!(next_speed(0.0), 1.5);
        assert_eq!(speed_label(1.0), "1×");
        assert_eq!(speed_label(1.5), "1.5×");
        assert_eq!(AudioOut::default().speed(), 1.0);
    }

    #[test]
    fn opus_round_trip() {
        // One second of a 440 Hz tone.
        let tone: Vec<f32> =
            (0..48_000).map(|i| (i as f32 * 440. * std::f32::consts::TAU / 48_000.).sin() * 0.5).collect();
        let bytes = encode_voice(&tone).unwrap();
        assert!(is_ogg_opus(&bytes));
        let clip = decode(bytes).unwrap();
        assert_eq!(clip.channels, 1);
        let secs = clip.duration().as_secs_f32();
        assert!((secs - 1.0).abs() < 0.05, "{secs}");
        let bars = clip.waveform(10);
        assert!(bars.iter().skip(1).take(8).all(|b| *b > 0.5), "{bars:?}");
    }

    /// Needs a sound device; run by hand: `cargo test -p accord-app plays_and -- --ignored`.
    #[test]
    #[ignore]
    fn plays_and_reports_position() {
        let tone: Vec<f32> = (0..48_000 * 2).map(|i| (i as f32 * 0.05).sin() * 0.1).collect();
        let clip = Clip { samples: tone.into(), channels: 1, rate: 48_000 };
        let mut out = AudioOut::default();
        if out.play("k".into(), &clip, Duration::from_millis(250)).is_err() {
            return;
        }
        // Devices can take a moment to start.
        let start = Instant::now();
        while out.position("k") <= Duration::from_millis(250) && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let a = out.position("k");
        assert!(a >= Duration::from_millis(250), "starts at the seek point: {a:?}");
        std::thread::sleep(Duration::from_millis(500));
        let b = out.position("k");
        let moved = b - a;
        assert!(moved > Duration::from_millis(350) && moved < Duration::from_millis(650), "{a:?} -> {b:?}");
        out.pause();
        assert!(!out.is_playing("k"));
        out.resume();
        std::thread::sleep(Duration::from_millis(1700));
        assert!(out.finished(), "{:?}", out.position("k"));
    }

    #[test]
    fn resample() {
        let s = vec![0.5f32; 44_100 * 2];
        let m = to_48k_mono(&s, 2, 44_100);
        assert!((m.len() as i64 - 48_000).abs() < 2);
    }
}
