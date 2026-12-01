//! Accord: the app shared by the desktop binary (`main.rs`) and the Android library
//! (`accord-android`).

#![recursion_limit = "256"]

// gpui-kit re-exports the one GPUI everything here shares.
extern crate gpui_kit as gpui;

mod app;
mod audio;
mod avatars;
mod bridge;
mod chat;
mod create;
mod demo;
mod highlight;
mod i18n;
mod info;
mod login;
pub mod applock;
pub mod os;
pub mod qr_scan;
pub mod viewer;
mod prefs;
mod reminders;
mod richtext;
mod settings;
mod theme;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub mod tray;
#[cfg(not(target_os = "android"))]
pub mod webview;

/// Whether a desktop system tray icon is currently active (used by close-to-tray).
#[cfg(all(target_os = "linux", not(target_os = "android")))]
pub struct TrayActive(pub bool);

#[cfg(all(target_os = "linux", not(target_os = "android")))]
impl gpui::Global for TrayActive {}
#[cfg_attr(target_os = "android", path = "video_android.rs")]
mod video;
/// Android video conversion, compiled everywhere so its helpers are unit-tested.
#[cfg(all(test, not(target_os = "android")))]
mod video_android;

use std::sync::Arc;

use accord_core::{AccountManager, Backend, BackendConfig, Paths};
use accord_store::SecretStore;
use gpui::{App, AppContext, Entity, Window};

pub use app::AppView;

/// Everything started before the UI: the Matrix backend, settings and reminders.
pub struct Boot {
    pub backend: Backend,
    pub mgr: Arc<AccountManager>,
    pub rt: tokio::runtime::Handle,
    pub demo: bool,
    prefs: prefs::Prefs,
    reminders: Option<reminders::Reminders>,
}

/// Load settings, start the backend and (in demo mode) fill it with sample data.
pub fn boot(paths: Paths, secrets: Arc<dyn SecretStore>, demo: bool) -> anyhow::Result<Boot> {
    let prefs = prefs::Prefs::load(&paths.data);
    i18n::set_language(&prefs.language);
    let reminders = reminders::Reminders::load(&paths.data);
    accord_notify::set_sounds(prefs.notification_sounds);
    let backend = Backend::start(BackendConfig::new(paths, secrets))?;
    let mgr = backend.manager().clone();
    let rt = backend.handle();
    if demo {
        demo::fill(&mgr);
    }
    Ok(Boot { backend, mgr, rt, demo, prefs, reminders: Some(reminders) })
}

/// The icon assets every window needs.
pub fn assets() -> gpui_kit_material::icons::Assets {
    gpui_kit_material::icons::Assets::new()
}

impl Boot {
    /// Fonts, the UI kit, the theme and the app's globals. Call once, inside `Application::run`.
    pub fn init_ui(&mut self, cx: &mut App) {
        // Roboto, which the Material type scale uses (Apache 2.0, see assets/fonts/COPYRIGHT).
        let fonts: Vec<std::borrow::Cow<'static, [u8]>> = vec![
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Roboto-Regular.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Roboto-Medium.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Roboto-Bold.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Roboto-Italic.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Roboto-MediumItalic.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Roboto-BoldItalic.ttf")),
        ];
        if let Err(e) = cx.text_system().add_fonts(fonts) {
            tracing::warn!("couldn't load the bundled fonts: {e}");
        }
        gpui_kit::init(cx);
        gpui_kit_material::init(cx);
        // Text without a type role uses the bundled Roboto too (not ".SystemUIFont", which
        // Linux has no font for).
        gpui_kit::component::Theme::global_mut(cx).font_family = "Roboto".into();
        // Material 3 Expressive, generated from the chosen accent; dark, light or the system's.
        let dark = self.prefs.dark(cx);
        let mode = if dark { gpui_kit::component::ThemeMode::Dark } else { gpui_kit::component::ThemeMode::Light };
        gpui_kit::component::Theme::change(mode, None, cx);
        gpui_kit_material::theme::init_component_theme(self.prefs.scheme(dark), self.prefs.text_scale, cx);
        cx.set_global(self.prefs.clone());
        cx.set_global(audio::AudioOut::default());
        // The microphone and speaker chosen in Settings.
        audio::set_input_device(self.prefs.audio_input.clone());
        cx.global_mut::<audio::AudioOut>().set_output(self.prefs.audio_output.clone());
        if let Some(r) = self.reminders.take() {
            cx.set_global(r);
        }
    }

    /// The app's root view, for the window's content.
    pub fn root_view(&self, window: &mut Window, cx: &mut App) -> Entity<AppView> {
        let (mgr, rt, demo) = (self.mgr.clone(), self.rt.clone(), self.demo);
        cx.new(|cx| AppView::new(mgr, rt, demo, window, cx))
    }
}
