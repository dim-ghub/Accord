//! Accord desktop app.

#![recursion_limit = "256"]

mod app;
mod bridge;
mod chat;
mod demo;
mod login;
mod theme;

use std::sync::Arc;

use accord_core::{Backend, BackendConfig, Paths};
use accord_store::{EncryptedFileSecretStore, KeyringSecretStore, SecretStore};
use gpui::{px, size, App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};
use gpui_component::{Root, Theme, ThemeMode};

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

    gpui_platform::application().with_assets(gpui_kit_assets::AllAssets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some("Accord".into()), ..Default::default() }),
                app_id: Some("dev.accord.Accord".into()),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| app::AppView::new(mgr.clone(), rt.clone(), demo, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .expect("open window");
        cx.activate(true);
    });

    backend.shutdown();
    Ok(())
}
