//! Accord for Android. `android-activity` starts [`android_main`] on its own thread when the
//! activity is created; it runs GPUI on the Android platform until the activity finishes.

#[cfg(target_os = "android")]
mod notify;
#[cfg(target_os = "android")]
mod push;
#[cfg(target_os = "android")]
mod headless;

#[cfg(target_os = "android")]
pub(crate) mod android {
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use accord_core::Paths;
    use accord_store::{KeyringSecretStore, SecretStore};
    use android_activity::AndroidApp;
    use gpui_kit::{App, Application, WindowOptions};
    use gpui_mobile::android::jni;
    use tracing_subscriber::prelude::*;

    /// A backend started without the UI (a push woke the app); the UI takes it over.
    pub(crate) static PENDING_BOOT: std::sync::Mutex<Option<accord_app::Boot>> = std::sync::Mutex::new(None);

    pub(crate) fn logging() {
        // GPUI's platform logs through `log`; Accord through `tracing`. Both go to logcat.
        android_logger::init_once(
            android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("accord"),
        );
        let filter =
            tracing_subscriber::EnvFilter::new("warn,accord_core=info,accord_app=info,matrix_sdk::latest_events=off,matrix_sdk_crypto::machine=error,matrix_sdk::event_cache::redecryptor=error,matrix_sdk_ui::timeline::controller::aggregations=error,matrix_sdk::http_client=off,gpui_component::theme::mono_font=error,gpui::text_system=error");
        let _ = tracing_subscriber::registry().with(paranoid_android::layer("accord")).with(filter).try_init();
    }

    /// Data in the app's private storage; the cache beside it.
    fn paths(app: &AndroidApp) -> anyhow::Result<Paths> {
        let data = app.internal_data_path().ok_or_else(|| anyhow::anyhow!("no internal data path"))?;
        let cache = data.parent().map(|p| p.join("cache")).unwrap_or_else(|| data.join("cache"));
        Ok(Paths::new(data.join("accord"), cache.join("accord")))
    }

    fn start(app: &AndroidApp) -> anyhow::Result<accord_app::Boot> {
        start_with(paths(app)?)
    }

    /// Start the backend with the app's private folders (`files/accord`, `cache/accord`).
    pub(crate) fn start_with(paths: Paths) -> anyhow::Result<accord_app::Boot> {
        // Demo data, for trying the app (and screenshots) without an account:
        // `adb shell touch /data/data/dev.accord.Accord/files/accord/demo` (debug builds).
        let demo = paths.data.join("demo").exists();
        let secrets: Arc<dyn SecretStore> = if demo {
            Arc::new(accord_store::MemorySecretStore::default())
        } else {
            // Android Keystore, through the keyring.
            Arc::new(KeyringSecretStore::platform()?)
        };
        accord_app::boot(paths, secrets, demo)
    }

    #[no_mangle]
    fn android_main(app: AndroidApp) {
        logging();
        jni::install_panic_hook();
        jni::init_platform(&app);
        let Some(platform) = jni::shared_platform() else {
            log::error!("the Android platform didn't start");
            return;
        };
        crate::headless::mark_started();
        // A push may already have started the backend in this process; take it over.
        let headless = PENDING_BOOT.lock().ok().and_then(|mut b| b.take());
        let boot = match headless.map(Ok).unwrap_or_else(|| start(&app)) {
            Ok(b) => Rc::new(RefCell::new(b)),
            Err(e) => {
                log::error!("Accord couldn't start: {e:#}");
                return;
            }
        };
        {
            let b = boot.borrow();
            crate::notify::install(&b.mgr, &b.backend);
            crate::push::install(&b.mgr, &b.backend);
        }
        crate::notify::request_permission();
        let b = boot.clone();
        // Blocks, driving the Android event loop; the callback runs once a window surface exists.
        Application::with_platform(platform.into_rc()).with_assets(accord_app::assets()).run(move |cx: &mut App| {
            b.borrow_mut().init_ui(cx);
            // Phones show one full-screen window.
            let opened =
                gpui_kit::open_window(WindowOptions { window_bounds: None, ..Default::default() }, cx, |window, cx| {
                    b.borrow().root_view(window, cx)
                });
            if let Err(e) = opened {
                log::error!("couldn't open the window: {e:#}");
            }
            cx.activate(true);
        });
        if let Ok(b) = Rc::try_unwrap(boot) {
            b.into_inner().backend.shutdown();
        }
    }
}
