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
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    use accord_core::{BackendEvent, Paths};
    use accord_store::{EncryptedFileSecretStore, KeyringSecretStore, SecretStore};
    use futures::StreamExt;
    use gpui_kit::{px, size, App, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions};

    fn show_or_open_window(boot: &Rc<RefCell<accord_app::Boot>>, cx: &mut App) {
        if let Some(handle) = cx.windows().into_iter().next() {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
            return;
        }
        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some("Accord".into()), ..Default::default() }),
                app_id: Some("dev.accord.Accord".into()),
                ..Default::default()
            },
            cx,
            |window, cx| boot.borrow().root_view(window, cx),
        )
        .expect("open window");
        cx.activate(true);
    }

    /// Links opened while Accord is already running reach it over a Unix socket.
    #[cfg(unix)]
    mod single_instance {
        use std::{
            io::{BufRead, BufReader, Write},
            os::unix::net::{UnixListener, UnixStream},
            path::PathBuf,
        };

        fn socket_path() -> PathBuf {
            let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let user = std::env::var("USER").unwrap_or_default();
            dir.join(format!("dev.accord.Accord-{user}.sock"))
        }

        /// Send `links` to a running instance; `false` when there is none.
        pub fn forward(links: &[String]) -> bool {
            let Ok(mut stream) = UnixStream::connect(socket_path()) else { return false };
            links.iter().all(|l| writeln!(stream, "{}", l.replace('\n', "")).is_ok())
        }

        /// Accept links from later launches for as long as this instance runs.
        pub fn listen() {
            let path = socket_path();
            // A socket left by a crashed instance: nobody answers, so take it over.
            if UnixStream::connect(&path).is_err() {
                let _ = std::fs::remove_file(&path);
            }
            let listener = match UnixListener::bind(&path) {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!("single-instance socket: {e}");
                    return;
                }
            };
            std::thread::spawn(move || {
                for conn in listener.incoming().flatten() {
                    for line in BufReader::new(conn).lines().map_while(Result::ok) {
                        accord_app::os::deliver_link(&line);
                    }
                }
            });
        }
    }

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
        let mut raw_args = std::env::args().skip(1);
        if raw_args.next().as_deref() == Some("--webview") {
            let title = raw_args.next().unwrap_or_else(|| "Accord".into());
            let url = raw_args.next().ok_or_else(|| anyhow::anyhow!("missing --webview url"))?;
            let is_call = raw_args.next().as_deref() != Some("widget");
            return accord_app::webview::run_subprocess(&title, &url, is_call);
        }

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
        // `accord matrix:r/room:server` / `accord https://matrix.to/#/…` (the desktop file's %u).
        let links: Vec<String> =
            std::env::args().skip(1).filter(|a| accord_core::parse_matrix_link(a).is_some()).collect();
        // Already running: hand the links to that instance instead of opening the stores twice.
        #[cfg(unix)]
        if !links.is_empty() && single_instance::forward(&links) {
            return Ok(());
        }
        for link in &links {
            accord_app::os::deliver_link(link);
        }
        #[cfg(unix)]
        single_instance::listen();
        let boot = accord_app::boot(paths, secrets, demo)?;

        // Desktop notifications, with actions routed back to the right account.
        #[cfg(target_os = "linux")]
        {
            let (tx, rx) = accord_notify::response_channel();
            boot.mgr.set_notification_sink(Arc::new(accord_notify::FreedesktopSink::new("Accord", tx)));
            boot.backend.spawn(accord_notify::pump_responses(boot.mgr.clone(), rx));
        }

        let app = gpui_platform::application()
            .with_assets(accord_app::assets())
            .with_quit_mode(QuitMode::Explicit);
        let boot = Rc::new(RefCell::new(boot));
        let b = boot.clone();
        app.run(move |cx: &mut App| {
            b.borrow_mut().init_ui(cx);

            // Desktop tray icon lives at the app level so closing the window hides to tray
            // without quitting, and clicking the tray (or a notification) reopens the window.
            #[cfg(target_os = "linux")]
            let has_tray = {
                let (mgr, rt) = {
                    let br = b.borrow();
                    (br.mgr.clone(), br.rt.clone())
                };
                let (ttx, mut trx) = futures::channel::mpsc::unbounded::<accord_app::tray::TrayCmd>();
                let handle = accord_app::tray::spawn(&rt, ttx, mgr.notifications().do_not_disturb());
                let active = handle.is_some();
                cx.set_global(accord_app::TrayActive(active));

                // Keep the tray unread badge updated even while the window is closed.
                if let Some(h) = handle {
                    let mgr_tray = mgr.clone();
                    rt.spawn(async move {
                        let mut inbox_rx = mgr_tray.inbox().subscribe();
                        let mut ev_rx = mgr_tray.subscribe();
                        loop {
                            let n = mgr_tray.inbox().totals().rooms;
                            h.update(|t| t.unread = n).await;
                            tokio::select! {
                                r = inbox_rx.next() => {
                                    if r.is_none() {
                                        break;
                                    }
                                }
                                r = ev_rx.recv() => {
                                    if matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                }

                // Handle tray menu actions (Show / DND / Quit).
                let b_tray = b.clone();
                let mgr_cmd = mgr.clone();
                cx.spawn(async move |cx| {
                    while let Some(cmd) = trx.next().await {
                        let _ = cx.update(|cx| match cmd {
                            accord_app::tray::TrayCmd::Show => show_or_open_window(&b_tray, cx),
                            accord_app::tray::TrayCmd::ToggleDnd => {
                                let n = mgr_cmd.notifications();
                                n.set_do_not_disturb(!n.do_not_disturb());
                            }
                            accord_app::tray::TrayCmd::Quit => cx.quit(),
                        });
                    }
                })
                .detach();

                // Reopen the window if a notification is clicked while closed to tray.
                let (open_tx, mut open_rx) = futures::channel::mpsc::unbounded::<()>();
                let mgr_ev = mgr.clone();
                rt.spawn(async move {
                    let mut rx = mgr_ev.subscribe();
                    while let Ok(ev) = rx.recv().await {
                        if matches!(ev, BackendEvent::OpenRoom(_)) {
                            let _ = open_tx.unbounded_send(());
                        }
                    }
                });
                let b_open = b.clone();
                cx.spawn(async move |cx| {
                    while open_rx.next().await.is_some() {
                        let _ = cx.update(|cx| {
                            if cx.windows().is_empty() {
                                show_or_open_window(&b_open, cx);
                            }
                        });
                    }
                })
                .detach();

                active
            };
            #[cfg(not(target_os = "linux"))]
            let has_tray = false;

            if !(start_minimised && has_tray) {
                show_or_open_window(&b, cx);
            }
        });

        match std::rc::Rc::try_unwrap(boot) {
            Ok(b) => b.into_inner().backend.shutdown(),
            Err(_) => tracing::warn!("backend still in use at exit"),
        }
        Ok(())
    }
}
