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

/// The status and navigation bars on Android; nothing on desktops.
pub fn safe_area() -> Insets {
    #[cfg(target_os = "android")]
    if let Some(win) = gpui_mobile::android::jni::platform().and_then(|p| p.primary_window()) {
        let i = win.safe_area_insets_logical();
        return Insets { top: i.top, bottom: i.bottom, left: i.left, right: i.right };
    }
    Insets::default()
}
