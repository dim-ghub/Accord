//! App preferences (appearance, chat behaviour, notifications), saved as JSON in the data
//! folder and shared through a GPUI global.

use std::path::PathBuf;

use gpui::{App, Global, Window};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    /// Chat bubbles, yours on the right.
    Bubbles,
    /// Everything on the left, no bubbles (IRC/Discord style).
    Compact,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: ThemeChoice,
    /// Seed colour the Material scheme is generated from.
    pub accent: u32,
    /// Android: take the accent from the system's Material You colours instead.
    pub system_colors: bool,
    /// Text size multiplier.
    pub text_scale: f32,
    pub layout: Layout,
    pub url_previews: bool,
    pub show_receipts: bool,
    /// Send read receipts privately (others don't see what you've read).
    pub private_receipts: bool,
    pub send_typing: bool,
    /// Interface language: a code from `i18n::LANGUAGES`, or "system".
    pub language: String,
    /// Tell servers you're online (presence).
    pub share_presence: bool,
    pub autoload_images: bool,
    pub notification_sounds: bool,
    /// Desktop: closing the window minimises to the tray instead of quitting.
    pub close_to_tray: bool,
    /// Ask for the PIN (or biometrics) when opening Accord. The PIN hash lives in the
    /// secret store (see `applock`).
    pub app_lock: bool,
    /// How long Accord may be in the background before it locks again (0 = immediately).
    pub lock_timeout_secs: u64,
    /// Android: offer fingerprint / face unlock on the lock screen.
    pub lock_biometric: bool,
    /// Microphone and speaker by name (`None`: the system's default).
    pub audio_input: Option<String>,
    pub audio_output: Option<String>,
    /// Voice messages: soften background noise, and even out the volume.
    pub noise_suppression: bool,
    pub auto_gain: bool,
    /// Last selected rail view (`"home"`, `"bridge:<protocol>"`, or `"space:<account>:<room>"`).
    pub last_server: Option<String>,
    /// Last opened room (`"<account>:<room>"`).
    pub last_room: Option<String>,
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            // Phones follow the system; desktops start dark.
            theme: if cfg!(target_os = "android") { ThemeChoice::System } else { ThemeChoice::Dark },
            accent: crate::theme::SEED,
            system_colors: true,
            text_scale: 1.0,
            layout: Layout::Bubbles,
            url_previews: true,
            show_receipts: true,
            private_receipts: false,
            send_typing: true,
            language: "system".into(),
            share_presence: true,
            autoload_images: true,
            notification_sounds: true,
            close_to_tray: true,
            app_lock: false,
            lock_timeout_secs: 60,
            lock_biometric: true,
            audio_input: None,
            audio_output: None,
            noise_suppression: true,
            auto_gain: true,
            last_server: None,
            last_room: None,
            file: None,
        }
    }
}

impl Global for Prefs {}

/// Accent choices offered in Settings (Material seeds).
pub const ACCENTS: [(u32, &str); 8] = [
    (0x7B61FF, "Violet"),
    (0x4285F4, "Blue"),
    (0x00897B, "Teal"),
    (0x43A047, "Green"),
    (0xF9A825, "Amber"),
    (0xF4511E, "Orange"),
    (0xE91E63, "Pink"),
    (0x8D6E63, "Brown"),
];

impl Prefs {
    pub fn load(data_dir: &std::path::Path) -> Self {
        let file = data_dir.join("prefs.json");
        let mut p: Prefs = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        p.file = Some(file);
        p
    }

    pub fn save(&self) {
        if let Some(f) = &self.file {
            if let Some(dir) = f.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(json) = serde_json::to_vec_pretty(self) {
                let _ = std::fs::write(f, json);
            }
        }
    }

    pub fn dark(&self, cx: &App) -> bool {
        match self.theme {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::System => gpui_kit_material::theme::system_dark(cx),
        }
    }

    /// The Material scheme for these settings: the system's Material You colours on Android
    /// (unless turned off), otherwise the chosen accent.
    pub fn scheme(&self, dark: bool) -> gpui_kit_material::color::Scheme {
        if self.system_colors {
            if let Some((seed, variant)) = crate::os::system_palette() {
                return crate::theme::scheme_with(seed, variant, dark);
            }
        }
        crate::theme::scheme_for(self.accent, dark)
    }

    pub fn get(cx: &App) -> &Prefs {
        cx.global::<Prefs>()
    }

    /// Change preferences, save them, and apply what shows (theme, accent, text size).
    pub fn update(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Prefs)) {
        let mut p = cx.global::<Prefs>().clone();
        f(&mut p);
        p.save();
        crate::i18n::set_language(&p.language);
        let dark = p.dark(cx);
        let mode = if dark { gpui_kit::component::ThemeMode::Dark } else { gpui_kit::component::ThemeMode::Light };
        gpui_kit::component::Theme::change(mode, Some(window), cx);
        let (target, scale) = (p.scheme(dark), p.text_scale);
        accord_notify::set_sounds(p.notification_sounds);
        cx.set_global(p);
        // The theme change animates (Material's slow effects); step it every frame until done.
        fn step(target: gpui_kit_material::color::Scheme, scale: f32, window: &mut Window, cx: &mut App) {
            if gpui_kit_material::theme::advance_component_theme(target, scale, window, cx) {
                window.on_next_frame(move |window, cx| step(target, scale, window, cx));
            }
        }
        step(target, scale, window, cx);
    }
}
