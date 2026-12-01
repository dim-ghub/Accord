//! Scanning QR codes with the camera (Android): `dev.accord.QrScanner` delivers greyscale
//! frames, shown as the viewfinder and decoded here with `rqrr`. Matrix QR codes (device
//! verification, MSC4108 sign-in) carry binary data, so codes are read as raw bytes.

/// The raw bytes of the first QR code found in a `w`×`h` greyscale image.
pub fn decode(w: usize, h: usize, luma: &[u8]) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || luma.len() < w * h {
        return None;
    }
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x]);
    for grid in img.detect_grids() {
        let mut out = Vec::new();
        if grid.decode_to(&mut out).is_ok() && !out.is_empty() {
            return Some(out);
        }
    }
    None
}

/// Greyscale → BGRA for the viewfinder, rotated upright.
pub fn luma_to_bgra(w: usize, h: usize, luma: &[u8], rotation: i32) -> Option<(usize, usize, Vec<u8>)> {
    if luma.len() < w * h {
        return None;
    }
    let mut px = Vec::with_capacity(w * h * 4);
    for &l in &luma[..w * h] {
        px.extend_from_slice(&[l, l, l, 255]);
    }
    Some(rotate(w, h, px, rotation))
}

fn rotate(w: usize, h: usize, px: Vec<u8>, degrees: i32) -> (usize, usize, Vec<u8>) {
    let deg = degrees.rem_euclid(360);
    if deg == 0 {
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
            let (s, d) = ((y * w + x) * 4, (ny * nw + nx) * 4);
            out[d..d + 4].copy_from_slice(&px[s..s + 4]);
        }
    }
    (nw, nh, out)
}

/// Whether this device can scan QR codes.
pub fn available() -> bool {
    cfg!(target_os = "android")
}

/// The latest camera frame: its number, size, sensor rotation and greyscale pixels.
pub struct CameraFrame {
    pub number: u64,
    pub width: usize,
    pub height: usize,
    pub rotation: i32,
    pub luma: Vec<u8>,
}

#[cfg(target_os = "android")]
mod camera {
    use ::jni::objects::JValue;
    use gpui_mobile::android::jni as gjni;

    const CLASS: &str = "dev.accord.QrScanner";

    pub fn start() -> Result<bool, String> {
        gjni::with_env(|env| {
            let act = gjni::activity(env)?;
            let class = gjni::find_app_class(env, CLASS)?;
            env.call_static_method(&class, ::jni::jni_str!("start"), ::jni::jni_sig!("(Landroid/app/Activity;)Z"), &[
                JValue::Object(&act),
            ])
            .and_then(|v| v.z())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
        })
    }

    pub fn stop() {
        let _ = gjni::with_env(|env| {
            let class = gjni::find_app_class(env, CLASS)?;
            env.call_static_method(&class, ::jni::jni_str!("stop"), ::jni::jni_sig!("()V"), &[]).map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
    }

    pub fn error() -> Option<String> {
        gjni::with_env(|env| {
            let class = gjni::find_app_class(env, CLASS)?;
            let v = env
                .call_static_method(&class, ::jni::jni_str!("takeError"), ::jni::jni_sig!("()Ljava/lang/String;"), &[])
                .and_then(|v| v.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok((!v.is_null()).then(|| gjni::get_string(env, &v)))
        })
        .ok()
        .flatten()
    }

    pub fn frame_since(seen: u64) -> Option<super::CameraFrame> {
        gjni::with_env(|env| {
            let class = gjni::find_app_class(env, CLASS)?;
            let err = |env: &mut ::jni::Env<'_>, e: ::jni::errors::Error| {
                env.exception_clear();
                e.to_string()
            };
            let n = env
                .call_static_method(&class, ::jni::jni_str!("frameNo"), ::jni::jni_sig!("()J"), &[])
                .and_then(|v| v.j())
                .map_err(|e| err(env, e))? as u64;
            if n == seen || n == 0 {
                return Ok(None);
            }
            let geo = env
                .call_static_method(&class, ::jni::jni_str!("geometry"), ::jni::jni_sig!("()[I"), &[])
                .and_then(|v| v.l())
                .map_err(|e| err(env, e))?;
            let geo = unsafe { ::jni::objects::JIntArray::from_raw(env, geo.into_raw() as ::jni::sys::jintArray) };
            let mut g = [0i32; 3];
            geo.get_region(env, 0, &mut g).map_err(|e| e.to_string())?;
            let data = env
                .call_static_method(&class, ::jni::jni_str!("frame"), ::jni::jni_sig!("()[B"), &[])
                .and_then(|v| v.l())
                .map_err(|e| err(env, e))?;
            if data.is_null() {
                return Ok(None);
            }
            let arr = unsafe { ::jni::objects::JByteArray::from_raw(env, data.into_raw() as ::jni::sys::jbyteArray) };
            let luma = env.convert_byte_array(&arr).map_err(|e| e.to_string())?;
            Ok(Some(super::CameraFrame {
                number: n,
                width: g[0].max(0) as usize,
                height: g[1].max(0) as usize,
                rotation: g[2],
                luma,
            }))
        })
        .ok()
        .flatten()
    }
}

/// The camera while the scanner is open; stops it when dropped.
pub struct Camera {
    _private: (),
}

impl Camera {
    /// Start the back camera. `Ok(None)` when the camera permission was just requested (try
    /// again once it's granted).
    pub fn start() -> Result<Option<Self>, String> {
        #[cfg(target_os = "android")]
        {
            return Ok(camera::start()?.then_some(Self { _private: () }));
        }
        #[allow(unreachable_code)]
        Err("There's no camera here".into())
    }

    pub fn frame_since(&self, seen: u64) -> Option<CameraFrame> {
        #[cfg(target_os = "android")]
        return camera::frame_since(seen);
        #[allow(unreachable_code)]
        {
            let _ = seen;
            None
        }
    }

    pub fn error(&self) -> Option<String> {
        #[cfg(target_os = "android")]
        return camera::error();
        #[allow(unreachable_code)]
        None
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        camera::stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render `data` as a QR code into a greyscale image with a quiet zone.
    fn render(data: &[u8]) -> (usize, usize, Vec<u8>) {
        let code = qrcode::QrCode::new(data).unwrap();
        let n = code.width();
        let (scale, quiet) = (6usize, 4usize);
        let size = (n + 2 * quiet) * scale;
        let mut luma = vec![255u8; size * size];
        for y in 0..n {
            for x in 0..n {
                if code[(x, y)] == qrcode::Color::Dark {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            luma[((y + quiet) * scale + dy) * size + (x + quiet) * scale + dx] = 0;
                        }
                    }
                }
            }
        }
        (size, size, luma)
    }

    #[test]
    fn decodes_binary_codes() {
        // Matrix verification codes start with "MATRIX" and carry binary keys.
        let mut data = b"MATRIX\x02\x00\x00\x0f".to_vec();
        data.extend((0u8..=255).step_by(7));
        let (w, h, luma) = render(&data);
        assert_eq!(decode(w, h, &luma), Some(data));
        assert_eq!(decode(w, h, &vec![255u8; w * h]), None);
    }

    #[test]
    fn viewfinder_rotation() {
        let (w, h, px) = luma_to_bgra(2, 1, &[10, 20], 90).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(px, vec![10, 10, 10, 255, 20, 20, 20, 255]);
    }
}
