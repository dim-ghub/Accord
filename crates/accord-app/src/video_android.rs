//! Video on Android: `dev.accord.VideoPlayback` (MediaPlayer → ImageReader) decodes and plays
//! the sound; frames arrive as I420 and are converted here to upright BGRA for GPUI. Same
//! interface as the desktop's GStreamer player (`video.rs`). Desktop builds compile this file
//! only for the conversion tests.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

#[cfg(target_os = "android")]
use std::{path::Path, time::Duration};

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Convert packed I420 (Y plane, then U and V at half resolution) to BGRA (BT.601, limited
/// range). `None` when `data` is too short for `w`×`h`.
pub fn i420_to_bgra(w: usize, h: usize, data: &[u8]) -> Option<Vec<u8>> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    if w == 0 || h == 0 || data.len() < w * h + 2 * cw * ch {
        return None;
    }
    let (y_plane, rest) = data.split_at(w * h);
    let (u_plane, v_plane) = rest.split_at(cw * ch);
    let mut out = vec![0u8; w * h * 4];
    for row in 0..h {
        for col in 0..w {
            let y = y_plane[row * w + col] as f32 - 16.0;
            let ci = (row / 2) * cw + col / 2;
            let u = u_plane[ci] as f32 - 128.0;
            let v = v_plane[ci] as f32 - 128.0;
            let c = 1.164 * y;
            let r = c + 1.596 * v;
            let g = c - 0.392 * u - 0.813 * v;
            let b = c + 2.017 * u;
            let o = (row * w + col) * 4;
            out[o] = b.clamp(0.0, 255.0) as u8;
            out[o + 1] = g.clamp(0.0, 255.0) as u8;
            out[o + 2] = r.clamp(0.0, 255.0) as u8;
            out[o + 3] = 255;
        }
    }
    Some(out)
}

/// Rotate a 4-byte-per-pixel image clockwise by 0, 90, 180 or 270 degrees.
pub fn rotate(w: usize, h: usize, px: Vec<u8>, degrees: i32) -> (usize, usize, Vec<u8>) {
    let deg = degrees.rem_euclid(360);
    if deg == 0 || px.len() != w * h * 4 {
        return (w, h, px);
    }
    let (nw, nh) = if deg == 180 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; px.len()];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match deg {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let (src, dst) = ((y * w + x) * 4, (ny * nw + nx) * 4);
            out[dst..dst + 4].copy_from_slice(&px[src..src + 4]);
        }
    }
    (nw, nh, out)
}

#[cfg(target_os = "android")]
mod jvm {
    use ::jni::objects::JValue;
    use gpui_mobile::android::jni as gjni;

    pub const CLASS: &str = "dev.accord.VideoPlayback";

    /// Call a static method; `f` reads the result.
    pub fn call<T>(
        name: &'static ::jni::strings::JNIStr,
        sig: ::jni::signature::MethodSignature<'static, 'static>,
        args: &[JValue<'_>],
        f: impl FnOnce(&mut ::jni::Env<'_>, ::jni::objects::JValueOwned<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        gjni::with_env(|env| {
            let class = gjni::find_app_class(env, CLASS)?;
            let v = env.call_static_method(&class, name, sig, args).map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            f(env, v)
        })
    }
}

pub fn available() -> bool {
    cfg!(target_os = "android")
}

/// The video's first frame (for the thumbnail).
#[cfg(target_os = "android")]
pub fn first_frame(path: &Path) -> Result<Frame, String> {
    use ::jni::objects::JValue;
    let bytes = gpui_mobile::android::jni::with_env(|env| {
        let class = gpui_mobile::android::jni::find_app_class(env, jvm::CLASS)?;
        let p = env.new_string(path.to_string_lossy()).map_err(|e| e.to_string())?;
        let v = env
            .call_static_method(&class, ::jni::jni_str!("firstFrame"), ::jni::jni_sig!("(Ljava/lang/String;)[B"), &[
                JValue::Object(&p),
            ])
            .and_then(|v| v.l())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
        if v.is_null() {
            return Err("couldn't read the video".into());
        }
        let arr = unsafe { ::jni::objects::JByteArray::from_raw(env, v.into_raw() as ::jni::sys::jbyteArray) };
        env.convert_byte_array(&arr).map_err(|e| e.to_string())
    })?;
    if bytes.len() < 8 {
        return Err("couldn't read the video".into());
    }
    let w = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let h = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let mut px = bytes[8..].to_vec();
    if px.len() != (w * h * 4) as usize {
        return Err("unexpected frame size".into());
    }
    for p in px.chunks_exact_mut(4) {
        p.swap(0, 2); // RGBA → BGRA
    }
    Ok(Frame { width: w, height: h, bgra: px })
}

pub struct VideoPlayer {
    id: i64,
}

#[cfg(target_os = "android")]
impl VideoPlayer {
    pub fn open(path: &Path) -> Result<Self, String> {
        use ::jni::objects::JValue;
        let id = gpui_mobile::android::jni::with_env(|env| {
            let class = gpui_mobile::android::jni::find_app_class(env, jvm::CLASS)?;
            let p = env.new_string(path.to_string_lossy()).map_err(|e| e.to_string())?;
            env.call_static_method(&class, ::jni::jni_str!("open"), ::jni::jni_sig!("(Ljava/lang/String;)J"), &[
                JValue::Object(&p),
            ])
            .and_then(|v| v.j())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
        })?;
        if id == 0 {
            return Err("This video can't be played".into());
        }
        Ok(Self { id })
    }

    fn void(&self, name: &'static ::jni::strings::JNIStr) {
        let _ = jvm::call(name, ::jni::jni_sig!("(J)V"), &[::jni::objects::JValue::Long(self.id)], |_, _| Ok(()));
    }

    fn int(&self, name: &'static ::jni::strings::JNIStr) -> i32 {
        jvm::call(name, ::jni::jni_sig!("(J)I"), &[::jni::objects::JValue::Long(self.id)], |_, v| {
            v.i().map_err(|e| e.to_string())
        })
        .unwrap_or(0)
    }

    pub fn play(&mut self) {
        self.void(::jni::jni_str!("play"));
    }
    pub fn pause(&self) {
        self.void(::jni::jni_str!("pause"));
    }
    pub fn is_playing(&self) -> bool {
        jvm::call(::jni::jni_str!("isPlaying"), ::jni::jni_sig!("(J)Z"), &[::jni::objects::JValue::Long(self.id)], |_, v| {
            v.z().map_err(|e| e.to_string())
        })
        .unwrap_or(false)
    }
    pub fn position(&self) -> Duration {
        Duration::from_millis(self.int(::jni::jni_str!("positionMs")).max(0) as u64)
    }
    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.int(::jni::jni_str!("durationMs")).max(0) as u64)
    }
    pub fn seek(&self, fraction: f32) {
        let _ = jvm::call(
            ::jni::jni_str!("seek"),
            ::jni::jni_sig!("(JF)V"),
            &[::jni::objects::JValue::Long(self.id), ::jni::objects::JValue::Float(fraction)],
            |_, _| Ok(()),
        );
    }
    /// A playback error to show, once.
    pub fn poll(&mut self) -> Option<String> {
        jvm::call(
            ::jni::jni_str!("takeError"),
            ::jni::jni_sig!("(J)Ljava/lang/String;"),
            &[::jni::objects::JValue::Long(self.id)],
            |env, v| {
                let o = v.l().map_err(|e| e.to_string())?;
                Ok((!o.is_null()).then(|| gpui_mobile::android::jni::get_string(env, &o)))
            },
        )
        .ok()
        .flatten()
    }
    /// The latest frame, if newer than `seen`.
    pub fn frame_since(&self, seen: u64) -> Option<(u64, Frame)> {
        let id = ::jni::objects::JValue::Long(self.id);
        let n = jvm::call(::jni::jni_str!("frameNo"), ::jni::jni_sig!("(J)J"), &[id], |_, v| {
            v.j().map_err(|e| e.to_string())
        })
        .ok()? as u64;
        if n == seen || n == 0 {
            return None;
        }
        let geo = jvm::call(::jni::jni_str!("geometry"), ::jni::jni_sig!("(J)[I"), &[id], |env, v| {
            let o = v.l().map_err(|e| e.to_string())?;
            let arr = unsafe { ::jni::objects::JIntArray::from_raw(env, o.into_raw() as ::jni::sys::jintArray) };
            let mut buf = [0i32; 3];
            arr.get_region(env, 0, &mut buf).map_err(|e| e.to_string())?;
            Ok(buf)
        })
        .ok()?;
        let data = jvm::call(::jni::jni_str!("frame"), ::jni::jni_sig!("(J)[B"), &[id], |env, v| {
            let o = v.l().map_err(|e| e.to_string())?;
            if o.is_null() {
                return Err("no frame".into());
            }
            let arr = unsafe { ::jni::objects::JByteArray::from_raw(env, o.into_raw() as ::jni::sys::jbyteArray) };
            env.convert_byte_array(&arr).map_err(|e| e.to_string())
        })
        .ok()?;
        let (w, h) = (geo[0].max(0) as usize, geo[1].max(0) as usize);
        let bgra = i420_to_bgra(w, h, &data)?;
        let (w, h, bgra) = rotate(w, h, bgra, geo[2]);
        Some((n, Frame { width: w as u32, height: h as u32, bgra }))
    }
}

#[cfg(target_os = "android")]
impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.void(::jni::jni_str!("close"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_grey_and_colour() {
        // 2×2: Y=235 (white), neutral chroma.
        let white = i420_to_bgra(2, 2, &[235, 235, 235, 235, 128, 128]).unwrap();
        assert!(white.chunks(4).all(|p| p[0] >= 254 && p[1] >= 254 && p[2] >= 254 && p[3] == 255));
        // Strong V (red-ish): red channel above blue.
        let red = i420_to_bgra(2, 2, &[81, 81, 81, 81, 90, 240]).unwrap();
        assert!(red[2] > 200 && red[0] < 60);
        assert!(i420_to_bgra(2, 2, &[0; 5]).is_none());
        // Odd sizes round chroma up.
        assert!(i420_to_bgra(3, 3, &[16; 9 + 4 + 4]).is_some());
    }

    #[test]
    fn rotates() {
        // 2×1: pixel A then B.
        let px = vec![1, 1, 1, 1, 2, 2, 2, 2];
        let (w, h, r) = rotate(2, 1, px.clone(), 90);
        assert_eq!((w, h), (1, 2));
        assert_eq!(r, vec![1, 1, 1, 1, 2, 2, 2, 2]);
        let (_, _, r) = rotate(2, 1, px.clone(), 180);
        assert_eq!(r, vec![2, 2, 2, 2, 1, 1, 1, 1]);
        let (w, h, r) = rotate(2, 1, px.clone(), 270);
        assert_eq!((w, h), (1, 2));
        assert_eq!(r, vec![2, 2, 2, 2, 1, 1, 1, 1]);
        assert_eq!(rotate(2, 1, px.clone(), 0).2, px);
    }
}
