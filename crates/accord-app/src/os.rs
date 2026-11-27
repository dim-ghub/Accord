//! Handing things to the operating system: opening links and files.

/// Open a web link (or any URL) in the system's handler.
pub fn open_url(url: &str) {
    #[cfg(target_os = "android")]
    if let Err(e) = gpui_mobile::packages::url_launcher::launch_url(url) {
        tracing::warn!("couldn't open {url}: {e}");
    }
    #[cfg(not(target_os = "android"))]
    let _ = open::that_detached(url);
}

/// Open a local file or folder in the system's handler. Android apps can't hand out raw
/// paths, so there it is a no-op that returns `false`.
pub fn open_path(path: &std::path::Path) -> bool {
    #[cfg(target_os = "android")]
    {
        tracing::info!("opening {} isn't supported on Android", path.display());
        false
    }
    #[cfg(not(target_os = "android"))]
    open::that_detached(path).is_ok()
}

/// Whether [`open_path`] works here (folders and downloaded files).
pub const CAN_OPEN_PATHS: bool = cfg!(not(target_os = "android"));

/// Space the system's bars take at each edge of the window, in logical pixels.
#[derive(Clone, Copy, Default)]
pub struct Insets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

/// The status and navigation bars (and the keyboard, when it is up) on Android; nothing on
/// desktops.
pub fn safe_area() -> Insets {
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let scale = jni::platform().and_then(|p| p.primary_window()).map(|w| w.scale_factor()).unwrap_or(1.0);
        match jni::window_insets() {
            Ok((l, t, r, b)) => {
                let lg = |v: i32| v as f32 / scale.max(0.5);
                return Insets { top: lg(t), bottom: lg(b), left: lg(l), right: lg(r) };
            }
            Err(e) => tracing::warn!("window insets: {e}"),
        }
    }
    Insets::default()
}

/// The system's Material You colours (Android 12+): the seed, as `0xRRGGBB`, and the style
/// the system builds its palette with. `None` on desktops.
pub fn system_palette() -> Option<(u32, gpui_kit_material::color::dynamic::Variant)> {
    #[cfg(target_os = "android")]
    {
        use gpui_kit_material::color::dynamic::Variant;
        use gpui_mobile::android::jni;
        let overlay = jni::system_theme_overlay()
            .inspect_err(|e| tracing::warn!("system theme: {e}"))
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        let field = |k: &str| overlay.as_ref().and_then(|o| o.get(k)).and_then(|v| v.as_str()).map(str::to_owned);
        let variant = match field("android.theme.customization.theme_style").as_deref() {
            Some("MONOCHROMATIC") => Variant::Monochrome,
            Some("NEUTRAL") => Variant::Neutral,
            Some("VIBRANT") => Variant::Vibrant,
            Some("EXPRESSIVE") => Variant::Expressive,
            Some("RAINBOW") => Variant::Rainbow,
            Some("FRUIT_SALAD") => Variant::FruitSalad,
            Some("CONTENT") => Variant::Content,
            Some("FIDELITY") => Variant::Fidelity,
            _ => Variant::TonalSpot,
        };
        // The chosen seed ("FF1B6EF3" or "#1B6EF3"), else the accent Android generated.
        let seed = field("android.theme.customization.system_palette")
            .and_then(|h| u32::from_str_radix(h.trim_start_matches('#'), 16).ok())
            .map(|v| v & 0xFF_FFFF)
            .or_else(|| jni::system_accent().inspect_err(|e| tracing::warn!("system accent: {e}")).ok());
        if let Some(seed) = seed {
            return Some((seed, variant));
        }
    }
    None
}

/// Android: keep the app running in the background (a foreground service with a quiet
/// notification) while something can't wait, such as verifying this device from another app.
/// Nothing on desktops.
pub fn keep_alive(on: bool) {
    #[cfg(target_os = "android")]
    if let Err(e) = gpui_mobile::android::jni::call_app_lifecycle("dev.accord.KeepAliveService", on) {
        tracing::warn!("keep alive: {e}");
    }
    let _ = on;
}
