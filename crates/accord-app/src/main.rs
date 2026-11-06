//! Accord desktop app.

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
mod prefs;
mod reminders;
mod richtext;
mod settings;
mod theme;
#[cfg(all(target_os = "linux", not(target_os = "android")))]
mod tray;
mod video;

use std::sync::Arc;

use accord_core::{Backend, BackendConfig, Paths};
use accord_store::{EncryptedFileSecretStore, KeyringSecretStore, SecretStore};
use gpui::{px, size, App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};

fn secret_store(paths: &Paths) -> anyhow::Result<Arc<dyn SecretStore>> {
    match KeyringSecretStore::platform() {
        Ok(k) => Ok(Arc::new(k)),
        Err(e) => {
            // No Secret Service running: fall back to a passphrase-protected file.
            let pass = std::env::var("ACCORD_SECRETS_PASSPHRASE").map_err(|_| {
                anyhow::anyhow!(
                    "no OS keyring available ({e}). Start a Secret Service (GNOME Keyring, KWallet, KeePassXC) \
                     or set ACCORD_SECRETS_PASSPHRASE to use an encrypted secrets file"
                )
            })?;
            Ok(Arc::new(EncryptedFileSecretStore::open(paths.secrets_file(), &pass)?))
        }
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,accord_core=info,matrix_sdk::latest_events=off".into()),
        )
        .init();

    let demo = std::env::var_os("ACCORD_DEMO").is_some();
    let paths = match std::env::var_os("ACCORD_DATA_DIR") {
        Some(d) => Paths::under(std::path::Path::new(&d)),
        None => Paths::platform_default()?,
    };
    let secrets: Arc<dyn SecretStore> =
        if demo { Arc::new(accord_store::MemorySecretStore::default()) } else { secret_store(&paths)? };

    let prefs = prefs::Prefs::load(&paths.data);
    i18n::set_language(&prefs.language);
    let reminders = reminders::Reminders::load(&paths.data);
    accord_notify::set_sounds(prefs.notification_sounds);
    // `--minimised` starts in the tray (for a desktop's own autostart entry).
    let start_minimised = std::env::args().any(|a| a == "--minimised");
    let backend = Backend::start(BackendConfig::new(paths, secrets))?;
    let mgr = backend.manager().clone();
    let rt = backend.handle();

    // Desktop notifications, with actions routed back to the right account.
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        let (tx, rx) = accord_notify::response_channel();
        mgr.set_notification_sink(Arc::new(accord_notify::FreedesktopSink::new("Accord", tx)));
        backend.spawn(accord_notify::pump_responses(mgr.clone(), rx));
    }
    if demo {
        demo::fill(&mgr);
    }

    gpui_platform::application().with_assets(gpui_kit_material::icons::Assets::new()).run(move |cx: &mut App| {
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
        // Material 3 Expressive, generated from the chosen accent; dark, light or the system's.
        let dark = prefs.dark(cx);
        let mode = if dark { gpui_kit::component::ThemeMode::Dark } else { gpui_kit::component::ThemeMode::Light };
        gpui_kit::component::Theme::change(mode, None, cx);
        gpui_kit_material::theme::init_component_theme(theme::scheme_for(prefs.accent, dark), prefs.text_scale, cx);
        cx.set_global(prefs.clone());
        cx.set_global(audio::AudioOut::default());
        cx.set_global(reminders);
        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some("Accord".into()), ..Default::default() }),
                app_id: Some("dev.accord.Accord".into()),
                ..Default::default()
            },
            cx,
            |window, cx| {
                if start_minimised {
                    window.minimize_window();
                }
                cx.new(|cx| app::AppView::new(mgr.clone(), rt.clone(), demo, window, cx))
            },
        )
        .expect("open window");
        cx.activate(true);
    });

    backend.shutdown();
    Ok(())
}
