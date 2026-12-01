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

/// Android: the UnifiedPush distributor that delivers pushes while Accord is closed (its app
/// name), or `Some("")` when none is installed. `None` on desktops.
pub fn push_distributor() -> Option<String> {
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let res = jni::with_env(|env| {
            let ctx = jni::activity(env)?;
            let class = jni::find_app_class(env, "dev.accord.UnifiedPush")?;
            let v = env
                .call_static_method(
                    &class,
                    ::jni::jni_str!("status"),
                    ::jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
                    &[::jni::objects::JValue::Object(&ctx)],
                )
                .and_then(|v| v.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok(jni::get_string(env, &v))
        });
        return res.inspect_err(|e| tracing::warn!("push status: {e}")).ok();
    }
    #[allow(unreachable_code)]
    None
}

/// Text and files another app shared to Accord (Android share sheet).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharePayload {
    pub text: Option<String>,
    /// Copies in the app's cache, readable by the backend.
    pub paths: Vec<std::path::PathBuf>,
}

impl SharePayload {
    /// `{"text": "...", "paths": ["/data/.../cache/shared/a.jpg", ...]}` from `dev.accord.ShareBridge`.
    pub fn parse(json: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        let text = v.get("text").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
        let paths: Vec<std::path::PathBuf> = v
            .get("paths")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|p| p.as_str()).map(std::path::PathBuf::from).collect())
            .unwrap_or_default();
        (text.is_some() || !paths.is_empty()).then_some(Self { text, paths })
    }
}

static SHARES: std::sync::Mutex<Option<futures::channel::mpsc::UnboundedSender<SharePayload>>> =
    std::sync::Mutex::new(None);

/// Hand a share to the UI; `false` when the UI isn't listening yet (the platform keeps it).
pub fn deliver_share(p: SharePayload) -> bool {
    SHARES.lock().ok().and_then(|tx| tx.as_ref().map(|tx| tx.unbounded_send(p).is_ok())).unwrap_or(false)
}

/// Shares from other apps, including any that arrived before the UI started.
pub fn subscribe_shares() -> futures::channel::mpsc::UnboundedReceiver<SharePayload> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let pending = jni::with_env(|env| {
            let class = jni::find_app_class(env, "dev.accord.ShareBridge")?;
            let v = env
                .call_static_method(&class, ::jni::jni_str!("drainPending"), ::jni::jni_sig!("()Ljava/lang/String;"), &[])
                .and_then(|v| v.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok(jni::get_string(env, &v))
        })
        .unwrap_or_default();
        for line in pending.lines() {
            if let Some(p) = SharePayload::parse(line) {
                let _ = tx.unbounded_send(p);
            }
        }
    }
    if let Ok(mut slot) = SHARES.lock() {
        *slot = Some(tx);
    }
    rx
}

static LINKS: std::sync::Mutex<Option<futures::channel::mpsc::UnboundedSender<accord_core::MatrixLink>>> =
    std::sync::Mutex::new(None);
static PENDING_LINKS: std::sync::Mutex<Vec<accord_core::MatrixLink>> = std::sync::Mutex::new(Vec::new());

/// A `matrix:` or `https://matrix.to/#/…` link opened from outside the app (Android intent,
/// desktop command line). Returns `false` for anything that isn't a Matrix link.
pub fn deliver_link(url: &str) -> bool {
    let Some(link) = accord_core::parse_matrix_link(url.trim()) else { return false };
    let sent = LINKS.lock().ok().and_then(|tx| tx.as_ref().map(|tx| tx.unbounded_send(link.clone()).is_ok()));
    if sent != Some(true) {
        if let Ok(mut pending) = PENDING_LINKS.lock() {
            pending.push(link);
        }
    }
    true
}

/// Links opened from outside, including any that arrived before the UI started.
pub fn subscribe_links() -> futures::channel::mpsc::UnboundedReceiver<accord_core::MatrixLink> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let pending = jni::with_env(|env| {
            let class = jni::find_app_class(env, "dev.accord.LinkBridge")?;
            let v = env
                .call_static_method(&class, ::jni::jni_str!("drainPending"), ::jni::jni_sig!("()Ljava/lang/String;"), &[])
                .and_then(|v| v.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok(jni::get_string(env, &v))
        })
        .unwrap_or_default();
        for line in pending.lines() {
            deliver_link(line);
        }
    }
    if let Ok(mut pending) = PENDING_LINKS.lock() {
        for link in pending.drain(..) {
            let _ = tx.unbounded_send(link);
        }
    }
    if let Ok(mut slot) = LINKS.lock() {
        *slot = Some(tx);
    }
    rx
}

static UNLOCKS: std::sync::Mutex<Option<futures::channel::mpsc::UnboundedSender<bool>>> = std::sync::Mutex::new(None);

/// The biometric prompt's outcome (Android), for the lock screen.
pub fn deliver_unlock(ok: bool) {
    if let Some(tx) = UNLOCKS.lock().ok().and_then(|t| t.clone()) {
        let _ = tx.unbounded_send(ok);
    }
}

pub fn subscribe_unlocks() -> futures::channel::mpsc::UnboundedReceiver<bool> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    if let Ok(mut slot) = UNLOCKS.lock() {
        *slot = Some(tx);
    }
    rx
}

/// Android: call a static `AppLock` method taking the activity and returning a boolean.
#[cfg(target_os = "android")]
fn app_lock_call(name: &'static ::jni::strings::JNIStr) -> bool {
    use gpui_mobile::android::jni;
    jni::with_env(|env| {
        let act = jni::activity(env)?;
        let class = jni::find_app_class(env, "dev.accord.AppLock")?;
        env.call_static_method(&class, name, ::jni::jni_sig!("(Landroid/app/Activity;)Z"), &[::jni::objects::JValue::Object(&act)])
            .and_then(|v| v.z())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
    })
    .inspect_err(|e| tracing::warn!("app lock: {e}"))
    .unwrap_or(false)
}

/// Whether fingerprint / face (or the device's screen lock) can unlock Accord.
pub fn biometrics_available() -> bool {
    #[cfg(target_os = "android")]
    return app_lock_call(::jni::jni_str!("available"));
    #[allow(unreachable_code)]
    false
}

/// Show the system's biometric prompt; the outcome arrives on [`subscribe_unlocks`].
/// Returns `false` when there is no prompt to show.
pub fn request_biometric_unlock() -> bool {
    #[cfg(target_os = "android")]
    return app_lock_call(::jni::jni_str!("authenticate"));
    #[allow(unreachable_code)]
    false
}

static ONLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static NETWORK: std::sync::Mutex<Vec<futures::channel::mpsc::UnboundedSender<bool>>> = std::sync::Mutex::new(Vec::new());

/// Whether the device has a network connection (Android's monitor; always true elsewhere,
/// where the accounts' sync state tells instead).
pub fn network_online() -> bool {
    ONLINE.load(std::sync::atomic::Ordering::Relaxed)
}

/// The platform's network monitor reports a change.
pub fn deliver_network(online: bool) {
    let prev = ONLINE.swap(online, std::sync::atomic::Ordering::Relaxed);
    if prev != online {
        if let Ok(mut subs) = NETWORK.lock() {
            subs.retain(|tx| tx.unbounded_send(online).is_ok());
        }
    }
}

/// Network changes. On Android this starts the system's network monitor.
pub fn subscribe_network() -> futures::channel::mpsc::UnboundedReceiver<bool> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    if let Ok(mut subs) = NETWORK.lock() {
        subs.push(tx);
    }
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let res = jni::with_env(|env| {
            let ctx = jni::activity(env)?;
            let class = jni::find_app_class(env, "dev.accord.NetworkMonitor")?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("start"),
                ::jni::jni_sig!("(Landroid/content/Context;)V"),
                &[::jni::objects::JValue::Object(&ctx)],
            )
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!("network monitor: {e}");
        }
    }
    rx
}

static MEDIA: std::sync::Mutex<Option<futures::channel::mpsc::UnboundedSender<Vec<std::path::PathBuf>>>> =
    std::sync::Mutex::new(None);

/// Android: whether the camera and photo picker entries are offered.
pub const HAS_CAMERA: bool = cfg!(target_os = "android");

/// Android: take a photo (`"photo"`) or video (`"video"`) with the camera app, or pick several
/// from the gallery (`"gallery"`). The files arrive on [`subscribe_media`].
pub fn pick_media(mode: &str) {
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let res = jni::with_env(|env| {
            let act = jni::activity(env)?;
            let class = jni::find_app_class(env, "dev.accord.MediaPickerActivity")?;
            let m = env.new_string(mode).map_err(|e| e.to_string())?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("start"),
                ::jni::jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
                &[::jni::objects::JValue::Object(&act), ::jni::objects::JValue::Object(&m)],
            )
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!("media picker: {e}");
        }
    }
    let _ = mode;
}

/// Files from the camera or photo picker (a JSON array of paths).
pub fn deliver_media(json: &str) {
    let paths: Vec<std::path::PathBuf> = serde_json::from_str::<Vec<String>>(json)
        .unwrap_or_default()
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect();
    if paths.is_empty() {
        return;
    }
    if let Some(tx) = MEDIA.lock().ok().and_then(|t| t.clone()) {
        let _ = tx.unbounded_send(paths);
    }
}

pub fn subscribe_media() -> futures::channel::mpsc::UnboundedReceiver<Vec<std::path::PathBuf>> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    if let Ok(mut slot) = MEDIA.lock() {
        *slot = Some(tx);
    }
    rx
}

/// Whether calls and room widgets open inside Accord (Android: WebView activity; desktop:
/// embedded wry/WebKitGTK window driven by the same widget driver).
pub const IN_APP_CALLS: bool = true;

/// An active in-app Element Call, shown in the floating minimized call bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCall {
    pub id: i64,
    pub room: accord_core::RoomKey,
    pub title: String,
}

#[cfg(not(target_os = "android"))]
enum WebViewCmd {
    Show,
    Close,
}

struct CallBridge {
    handle: std::sync::Arc<accord_core::matrix_sdk::widget::WidgetDriverHandle>,
    ended: Option<tokio::sync::oneshot::Sender<()>>,
    #[cfg(not(target_os = "android"))]
    cmd: tokio::sync::mpsc::UnboundedSender<WebViewCmd>,
}

static CALLS: std::sync::Mutex<Option<std::collections::HashMap<i64, CallBridge>>> = std::sync::Mutex::new(None);
static NEXT_CALL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);
static ACTIVE_CALL: std::sync::Mutex<Option<ActiveCall>> = std::sync::Mutex::new(None);
static ACTIVE_CALL_SUBS: std::sync::Mutex<Vec<futures::channel::mpsc::UnboundedSender<Option<ActiveCall>>>> =
    std::sync::Mutex::new(Vec::new());

fn set_active_call(call: Option<ActiveCall>) {
    if let Ok(mut slot) = ACTIVE_CALL.lock() {
        *slot = call.clone();
    }
    if let Ok(mut subs) = ACTIVE_CALL_SUBS.lock() {
        subs.retain(|tx| tx.unbounded_send(call.clone()).is_ok());
    }
}

/// Subscribe to active in-app call state changes (for the floating minimized call bar).
pub fn subscribe_active_call() -> futures::channel::mpsc::UnboundedReceiver<Option<ActiveCall>> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    if let Ok(slot) = ACTIVE_CALL.lock() {
        let _ = tx.unbounded_send(slot.clone());
    }
    if let Ok(mut subs) = ACTIVE_CALL_SUBS.lock() {
        subs.push(tx);
    }
    rx
}

/// Bring the active call window back to the foreground.
pub fn focus_active_call() {
    let id = ACTIVE_CALL.lock().ok().and_then(|c| c.as_ref().map(|c| c.id));
    let Some(id) = id else { return };
    #[cfg(not(target_os = "android"))]
    if let Some(cmd) = CALLS.lock().ok().and_then(|c| c.as_ref()?.get(&id).map(|b| b.cmd.clone())) {
        let _ = cmd.send(WebViewCmd::Show);
    }
    #[cfg(target_os = "android")]
    let _ = id;
}

/// End the active in-app call from the floating minimized call bar.
pub fn hangup_active_call() {
    let id = ACTIVE_CALL.lock().ok().and_then(|c| c.as_ref().map(|c| c.id));
    let Some(id) = id else { return };
    #[cfg(not(target_os = "android"))]
    if let Some(cmd) = CALLS.lock().ok().and_then(|c| c.as_ref()?.get(&id).map(|b| b.cmd.clone())) {
        let _ = cmd.send(WebViewCmd::Close);
    }
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let _ = jni::with_env(|env| {
            let class = jni::find_app_class(env, "dev.accord.CallActivity")?;
            let _ = env.call_static_method(
                &class,
                ::jni::jni_str!("closeSession"),
                ::jni::jni_sig!("(J)V"),
                &[::jni::objects::JValue::Long(id)],
            );
            env.exception_clear();
            Ok(())
        });
    }
    call_ended(id);
}

/// Join or start `key`'s call inside the app. Returns an error to show, if any.
pub async fn open_call(
    mgr: std::sync::Arc<accord_core::AccountManager>,
    key: accord_core::RoomKey,
    video: bool,
) -> Result<(), String> {
    let session = mgr.account(&key.account).map_err(|e| e.to_string())?.start_element_call(&key.room, video).await
        .map_err(|e| e.to_string())?;
    run_session(session, key, true).await
}

/// A widget's request for access, waiting for the person's answer.
pub struct CapabilityRequest {
    pub widget: String,
    pub capabilities: Vec<String>,
    pub answer: futures::channel::oneshot::Sender<bool>,
}

static CAP_REQUESTS: std::sync::Mutex<Option<futures::channel::mpsc::UnboundedSender<CapabilityRequest>>> =
    std::sync::Mutex::new(None);

/// Widgets asking for access (the UI shows an Allow / Deny prompt).
pub fn subscribe_capability_requests() -> futures::channel::mpsc::UnboundedReceiver<CapabilityRequest> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    if let Ok(mut slot) = CAP_REQUESTS.lock() {
        *slot = Some(tx);
    }
    rx
}

/// Open a room widget inside the app (Android), asking the person before granting it access.
pub async fn open_widget(
    mgr: std::sync::Arc<accord_core::AccountManager>,
    key: accord_core::RoomKey,
    widget: accord_core::Widget,
) -> Result<(), String> {
    let ask: std::sync::Arc<
        dyn Fn(String, Vec<String>) -> futures::future::BoxFuture<'static, bool> + Send + Sync,
    > = std::sync::Arc::new(|widget, capabilities| {
        Box::pin(async move {
            let (tx, rx) = futures::channel::oneshot::channel();
            let sent = CAP_REQUESTS
                .lock()
                .ok()
                .and_then(|s| s.as_ref().map(|s| s.unbounded_send(CapabilityRequest { widget, capabilities, answer: tx }).is_ok()))
                .unwrap_or(false);
            sent && rx.await.unwrap_or(false)
        })
    });
    let session = mgr
        .account(&key.account)
        .map_err(|e| e.to_string())?
        .open_widget(&key.room, &widget, ask)
        .await
        .map_err(|e| e.to_string())?;
    run_session(session, key, false).await
}

/// Show a widget-API web view (a call, or another widget) and bridge it until it closes.
async fn run_session(session: accord_core::CallSession, room: accord_core::RoomKey, call: bool) -> Result<(), String> {
    let id = NEXT_CALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let handle = std::sync::Arc::new(session.handle);
    let (ended_tx, mut ended_rx) = tokio::sync::oneshot::channel::<()>();
    #[cfg(not(target_os = "android"))]
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<WebViewCmd>();
    if let Ok(mut calls) = CALLS.lock() {
        calls.get_or_insert_with(Default::default).insert(
            id,
            CallBridge {
                handle: handle.clone(),
                ended: Some(ended_tx),
                #[cfg(not(target_os = "android"))]
                cmd: cmd_tx,
            },
        );
    }
    if call {
        set_active_call(Some(ActiveCall { id, room, title: session.title.clone() }));
    }

    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let open_res = jni::with_env(|env| {
            let act = jni::activity(env)?;
            let class = jni::find_app_class(env, "dev.accord.CallActivity")?;
            let url = env.new_string(&session.url).map_err(|e| e.to_string())?;
            let title = env.new_string(&session.title).map_err(|e| e.to_string())?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("start"),
                ::jni::jni_sig!("(Landroid/app/Activity;JLjava/lang/String;Ljava/lang/String;Z)V"),
                &[
                    ::jni::objects::JValue::Object(&act),
                    ::jni::objects::JValue::Long(id),
                    ::jni::objects::JValue::Object(&url),
                    ::jni::objects::JValue::Object(&title),
                    ::jni::objects::JValue::Bool(call),
                ],
            )
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = open_res {
            if call {
                set_active_call(None);
            }
            call_ended(id);
            return Err(e);
        }
        // Driver → Element Call, until the call screen closes.
        loop {
            tokio::select! {
                msg = handle.recv() => match msg {
                    Some(json) => to_widget(id, &json),
                    None => break,
                },
                _ = &mut ended_rx => break,
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let exe = std::env::current_exe().map_err(|e| format!("locate accord binary: {e}"))?;
        let mut child = tokio::process::Command::new(exe)
            .arg("--webview")
            .arg(&session.title)
            .arg(&session.url)
            .arg(if call { "call" } else { "widget" })
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                if call {
                    set_active_call(None);
                }
                call_ended(id);
                format!("start web-view window: {e}")
            })?;
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut lines = stdout.map(|s| BufReader::new(s).lines());

        loop {
            tokio::select! {
                msg = handle.recv() => match msg {
                    Some(json) => {
                        if let Some(ref mut w) = stdin {
                            let line = format!("{}\n", json.replace('\n', " "));
                            if w.write_all(line.as_bytes()).await.is_err() || w.flush().await.is_err() {
                                break;
                            }
                        }
                    }
                    None => break,
                },
                line = async {
                    match lines.as_mut() {
                        Some(l) => l.next_line().await,
                        None => std::future::pending().await,
                    }
                } => match line {
                    Ok(Some(json)) if !json.trim().is_empty() => {
                        handle.send(json);
                    }
                    Ok(Some(_)) => {}
                    _ => break,
                },
                cmd = cmd_rx.recv() => match cmd {
                    Some(WebViewCmd::Show) => {
                        if let Some(ref mut w) = stdin {
                            let _ = w.write_all(format!("{}\n", crate::webview::CMD_SHOW).as_bytes()).await;
                            let _ = w.flush().await;
                        }
                    }
                    Some(WebViewCmd::Close) => {
                        if let Some(ref mut w) = stdin {
                            let _ = w.write_all(format!("{}\n", crate::webview::CMD_CLOSE).as_bytes()).await;
                            let _ = w.flush().await;
                        }
                        break;
                    }
                    None => break,
                },
                _ = &mut ended_rx => break,
            }
        }
        let _ = child.kill().await;
    }

    if call {
        if ACTIVE_CALL.lock().ok().and_then(|c| c.as_ref().map(|c| c.id)) == Some(id) {
            set_active_call(None);
        }
    }
    let _ = CALLS.lock().ok().and_then(|mut c| c.as_mut()?.remove(&id));
    Ok(())
}

#[cfg(target_os = "android")]
fn to_widget(id: i64, json: &str) {
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let res = jni::with_env(|env| {
            let class = jni::find_app_class(env, "dev.accord.CallActivity")?;
            let msg = env.new_string(json).map_err(|e| e.to_string())?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("toWidget"),
                ::jni::jni_sig!("(JLjava/lang/String;)V"),
                &[::jni::objects::JValue::Long(id), ::jni::objects::JValue::Object(&msg)],
            )
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!("call bridge: {e}");
        }
    }
}

/// A widget API message from Element Call (Android web view).
pub fn call_from_widget(id: i64, json: String) {
    let handle = CALLS.lock().ok().and_then(|c| c.as_ref()?.get(&id).map(|b| b.handle.clone()));
    if let Some(h) = handle {
        h.send(json);
    }
}

/// The call screen closed: stop forwarding, which disconnects the widget driver.
pub fn call_ended(id: i64) {
    let bridge = CALLS.lock().ok().and_then(|mut c| c.as_mut()?.remove(&id));
    if let Some(mut b) = bridge {
        if let Some(tx) = b.ended.take() {
            let _ = tx.send(());
        }
    }
}

/// Best-effort current GPS/network coordinates (Android `LocationManager`; `None` on desktop).
pub fn current_location() -> Option<(f64, f64)> {
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni;
        let coords = jni::with_env(|env| {
            let ctx = jni::activity(env)?;
            let class = jni::find_app_class(env, "dev.accord.LocationHelper")?;
            let v = env
                .call_static_method(
                    &class,
                    ::jni::jni_str!("getLastLocation"),
                    ::jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
                    &[::jni::objects::JValue::Object(&ctx)],
                )
                .and_then(|v| v.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok(jni::get_string(env, &v))
        })
        .ok()?;
        let (lat, lon) = coords.trim().split_once(',')?;
        return Some((lat.parse().ok()?, lon.parse().ok()?));
    }
    #[cfg(not(target_os = "android"))]
    None
}

#[cfg(test)]
mod share_tests {
    use super::SharePayload;

    #[test]
    fn parses_shares() {
        let p = SharePayload::parse(r#"{"text":" hi ","paths":["/c/a.jpg"]}"#).unwrap();
        assert_eq!(p.text.as_deref(), Some("hi"));
        assert_eq!(p.paths, vec![std::path::PathBuf::from("/c/a.jpg")]);
        assert_eq!(SharePayload::parse(r#"{"text":"","paths":[]}"#), None);
        assert_eq!(SharePayload::parse("nope"), None);
    }

    #[test]
    fn queues_links_until_subscribed() {
        assert!(!super::deliver_link("https://example.org"));
        assert!(super::deliver_link("matrix:r/room:example.org"));
        let mut rx = super::subscribe_links();
        let got = rx.try_recv().ok();
        assert_eq!(got.and_then(|l| l.room().map(str::to_owned)).as_deref(), Some("#room:example.org"));
    }
}

/// Phase of an Android predictive back gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackPhase {
    Started,
    Progressed,
    Cancelled,
    Invoked,
}

/// Predictive back gesture event delivered from Android's `OnBackAnimationCallback`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackGesture {
    pub phase: BackPhase,
    pub progress: f32,
    /// `0` = left edge, `1` = right edge.
    pub edge: i32,
}

/// Phase of a horizontal panel swipe gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwipePhase {
    Moved,
    Ended,
    Cancelled,
}

/// Horizontal swipe event recognized from single-finger touch input on Android.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizontalSwipe {
    pub phase: SwipePhase,
    pub dx: f32,
    pub velocity_x: f32,
    pub width: f32,
}

/// Enable or disable Android's in-app predictive back callback. When disabled (at the root
/// screen), Android plays its native predictive back-to-home animation.
pub fn set_back_enabled(enabled: bool) {
    #[cfg(target_os = "android")]
    gpui_mobile::android::jni::set_back_callback_enabled(enabled);
    let _ = enabled;
}

/// Subscribe to Android predictive back gesture events (no-op stream on desktop).
pub fn subscribe_back() -> futures::channel::mpsc::UnboundedReceiver<BackGesture> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni::{self, BackGesturePhase};
        jni::set_back_gesture_callback(move |ev| {
            let phase = match ev.phase {
                BackGesturePhase::Started => BackPhase::Started,
                BackGesturePhase::Progressed => BackPhase::Progressed,
                BackGesturePhase::Cancelled => BackPhase::Cancelled,
                BackGesturePhase::Invoked => BackPhase::Invoked,
            };
            let _ = tx.unbounded_send(BackGesture { phase, progress: ev.progress, edge: ev.edge });
        });
    }
    #[cfg(not(target_os = "android"))]
    let _ = tx;
    rx
}

/// Subscribe to horizontal touch swipe gestures on Android (no-op stream on desktop).
pub fn subscribe_swipe() -> futures::channel::mpsc::UnboundedReceiver<HorizontalSwipe> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni::{self, SwipePhase as JniSwipePhase};
        jni::set_horizontal_swipe_callback(move |ev| {
            let phase = match ev.phase {
                JniSwipePhase::Moved => SwipePhase::Moved,
                JniSwipePhase::Ended => SwipePhase::Ended,
                JniSwipePhase::Cancelled => SwipePhase::Cancelled,
            };
            let _ = tx.unbounded_send(HorizontalSwipe {
                phase,
                dx: ev.dx,
                velocity_x: ev.velocity_x,
                width: ev.width,
            });
        });
    }
    #[cfg(not(target_os = "android"))]
    let _ = tx;
    rx
}
