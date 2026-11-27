//! Accord desktop app.
//!
//! On Android the app is `crates/accord-android` (a library the Android activity loads); this
//! binary does nothing there.

#[cfg(target_os = "android")]
fn main() {
    eprintln!("Accord on Android is the accord-android library, started by its activity");
}

#[cfg(not(target_os = "android"))]
fn main() -> anyhow::Result<()> {
    desktop::main()
}

#[cfg(not(target_os = "android"))]
mod desktop {
    use std::sync::Arc;

    use accord_core::Paths;
    use accord_store::{EncryptedFileSecretStore, KeyringSecretStore, SecretStore};
    use gpui_kit::{px, size, App, Bounds, TitlebarOptions, WindowBounds, WindowOptions};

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

    pub fn main() -> anyhow::Result<()> {
        tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "warn,accord_core=info,matrix_sdk::latest_events=off,matrix_sdk_crypto::machine=error,matrix_sdk::event_cache::redecryptor=error,matrix_sdk_ui::timeline::controller::aggregations=error,matrix_sdk::http_client=off,gpui_component::theme::mono_font=error,gpui::text_system=error".into()),
            )
            .init();

        let demo = std::env::var_os("ACCORD_DEMO").is_some();
        let paths = match std::env::var_os("ACCORD_DATA_DIR") {
            Some(d) => Paths::under(std::path::Path::new(&d)),
            None => Paths::platform_default()?,
        };
        let secrets: Arc<dyn SecretStore> =
            if demo { Arc::new(accord_store::MemorySecretStore::default()) } else { secret_store(&paths)? };
        // `--minimised` starts in the tray (for a desktop's own autostart entry).
        let start_minimised = std::env::args().any(|a| a == "--minimised");
        let boot = accord_app::boot(paths, secrets, demo)?;

        // Desktop notifications, with actions routed back to the right account.
        #[cfg(target_os = "linux")]
        {
            let (tx, rx) = accord_notify::response_channel();
            boot.mgr.set_notification_sink(Arc::new(accord_notify::FreedesktopSink::new("Accord", tx)));
            boot.backend.spawn(accord_notify::pump_responses(boot.mgr.clone(), rx));
        }

        let app = gpui_platform::application().with_assets(accord_app::assets());
        let boot = std::rc::Rc::new(std::cell::RefCell::new(boot));
        let b = boot.clone();
        app.run(move |cx: &mut App| {
            b.borrow_mut().init_ui(cx);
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
                    b.borrow().root_view(window, cx)
                },
            )
            .expect("open window");
            cx.activate(true);
        });

        match std::rc::Rc::try_unwrap(boot) {
            Ok(b) => b.into_inner().backend.shutdown(),
            Err(_) => tracing::warn!("backend still in use at exit"),
        }
        Ok(())
    }
}
