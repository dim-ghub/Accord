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
    /// Text size multiplier.
    pub text_scale: f32,
    pub layout: Layout,
    pub url_previews: bool,
    pub show_receipts: bool,
    /// Send read receipts privately (others don't see what you've read).
    pub private_receipts: bool,
    pub send_typing: bool,
    /// Tell servers you're online (presence).
    pub share_presence: bool,
    pub autoload_images: bool,
    pub notification_sounds: bool,
    /// Start Accord when you log in (Linux autostart entry).
    pub autostart: bool,
    /// Start minimised (with the tray, out of the way).
    pub start_minimised: bool,
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            accent: crate::theme::SEED,
            text_scale: 1.0,
            layout: Layout::Bubbles,
            url_previews: true,
            show_receipts: true,
            private_receipts: false,
            send_typing: true,
            share_presence: true,
            autoload_images: true,
            notification_sounds: true,
            autostart: false,
            start_minimised: false,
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

    /// Write or remove the XDG autostart entry to match the preference.
    pub fn apply_autostart(&self) {
        let Some(dir) = directories::BaseDirs::new().map(|d| d.config_dir().join("autostart")) else { return };
        let file = dir.join("dev.accord.Accord.desktop");
        if !self.autostart {
            let _ = std::fs::remove_file(file);
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            file,
            format!(
                "[Desktop Entry]\nType=Application\nName=Accord\nComment=Matrix and Beeper chats\nExec=\"{}\"\nIcon=dev.accord.Accord\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            ),
        );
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

    pub fn get(cx: &App) -> &Prefs {
        cx.global::<Prefs>()
    }

    /// Change preferences, save them, and apply what shows (theme, accent, text size).
    pub fn update(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Prefs)) {
        let mut p = cx.global::<Prefs>().clone();
        f(&mut p);
        p.save();
        p.apply_autostart();
        let dark = p.dark(cx);
        let mode = if dark { gpui_kit::component::ThemeMode::Dark } else { gpui_kit::component::ThemeMode::Light };
        gpui_kit::component::Theme::change(mode, Some(window), cx);
        let (target, scale) = (crate::theme::scheme_for(p.accent, dark), p.text_scale);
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
