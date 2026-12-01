//! Android notifications: posts accord-notify's payloads through `dev.accord.AndroidNotifier`
//! (MessagingStyle, inline Reply, Mark as read) and feeds taps and replies back to the
//! [`accord_core::AccountManager`].

use std::sync::{Arc, OnceLock};

use accord_core::AccountManager;
use accord_notify::{ChannelSink, ResponseSender, SinkCommand};
use gpui_mobile::android::jni as gjni;
use jni::objects::{JObject, JValue};

const NOTIFIER: &str = "dev.accord.AndroidNotifier";

/// Where `nativeOnAction` sends what the user did, once the backend is running.
static RESPONSES: OnceLock<ResponseSender> = OnceLock::new();
/// For handling an action synchronously (the receiver waits so the process stays alive).
static BACKEND: OnceLock<(Arc<AccountManager>, tokio::runtime::Handle)> = OnceLock::new();

/// Post or remove a notification on Android.
fn run(cmd: &SinkCommand) -> Result<(), String> {
    gjni::with_env(|env| {
        let ctx = gjni::activity(env)?;
        let class = gjni::find_app_class(env, NOTIFIER)?;
        let res = match cmd {
            SinkCommand::Show(n) => {
                let payload = env.new_string(accord_notify::android_payload(n)).map_err(|e| e.to_string())?;
                env.call_static_method(
                    &class,
                    jni::jni_str!("show"),
                    jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
                    &[JValue::Object(&ctx), JValue::Object(&payload)],
                )
            }
            SinkCommand::Dismiss { key, id } => {
                let tag = env.new_string(accord_notify::android_tag(key)).map_err(|e| e.to_string())?;
                env.call_static_method(
                    &class,
                    jni::jni_str!("dismiss"),
                    jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;I)V"),
                    &[JValue::Object(&ctx), JValue::Object(&tag), JValue::Int(*id as i32)],
                )
            }
        };
        if let Err(e) = res {
            env.exception_describe();
            env.exception_clear();
            return Err(e.to_string());
        }
        Ok(())
    })
}

/// Ask for the notification permission (Android 13+) and create the channels. Needs the
/// activity, so only the UI calls it.
pub fn request_permission() {
    if let Err(e) = request_permission_inner() {
        tracing::warn!("notification permission: {e}");
    }
}

fn request_permission_inner() -> Result<(), String> {
    gjni::with_env(|env| {
        let act = gjni::activity(env)?;
        let class = gjni::find_app_class(env, NOTIFIER)?;
        if let Err(e) = env.call_static_method(
            &class,
            jni::jni_str!("requestPermission"),
            jni::jni_sig!("(Landroid/app/Activity;)V"),
            &[JValue::Object(&act)],
        ) {
            env.exception_describe();
            env.exception_clear();
            return Err(e.to_string());
        }
        Ok(())
    })
}

/// Actions (taps, replies) that arrived before the backend was ready.
fn drain_pending() -> Vec<String> {
    gjni::with_env(|env| {
        let class = gjni::find_app_class(env, NOTIFIER)?;
        let v = env
            .call_static_method(&class, jni::jni_str!("drainPending"), jni::jni_sig!("()Ljava/lang/String;"), &[])
            .and_then(|v| v.l())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
        Ok(gjni::get_string(env, &v))
    })
    .map(|s| s.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect())
    .unwrap_or_default()
}

/// Install the Android notification sink on `mgr` and start routing user actions. Once per
/// process (a push may have installed it before the UI started).
pub fn install(mgr: &Arc<AccountManager>, backend: &accord_core::Backend) {
    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if INSTALLED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let (sink, mut commands) = ChannelSink::new();
    mgr.set_notification_sink(Arc::new(sink));
    backend.spawn(async move {
        while let Some(cmd) = commands.recv().await {
            // The Android context is swapped (headless → activity) once; never let a JNI
            // hiccup end this loop.
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&cmd))) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!("android notification: {e}"),
                Err(_) => tracing::warn!("android notification: JNI call panicked"),
            }
        }
    });

    let (tx, rx) = accord_notify::response_channel();
    for json in drain_pending() {
        if let Some(r) = accord_notify::parse_android_action(&json) {
            let _ = tx.send(r);
        }
    }
    let _ = RESPONSES.set(tx);
    let _ = BACKEND.set((mgr.clone(), backend.handle()));
    backend.spawn(accord_notify::pump_responses(mgr.clone(), rx));
}

/// `AndroidNotifier.nativeHandleAction(String json)`: like `nativeOnAction` but waits (≤ 8 s)
/// until the reply is sent or the room marked read. Called on a worker thread under
/// `goAsync()` when a push started the app in the background.
///
/// # Safety
/// Called by the JVM with a valid `json` string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_AndroidNotifier_nativeHandleAction(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    json: *mut std::ffi::c_void,
) -> u8 {
    let Some((mgr, rt)) = BACKEND.get() else { return 0 };
    let raw = json as jni::sys::jobject;
    let text = gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default();
    let Some(resp) = accord_notify::parse_android_action(&text) else { return 1 };
    let mgr = mgr.clone();
    let res = rt.block_on(async move {
        tokio::time::timeout(std::time::Duration::from_secs(8), mgr.handle_notification_response(resp)).await
    });
    if !matches!(res, Ok(Ok(()))) {
        tracing::warn!("notification action didn't complete");
    }
    1
}

/// `AndroidNotifier.nativeOnAction(String json)`: a tap, reply, "Mark as read" or swipe-away.
/// Returns whether it was handled (otherwise Java queues it until the app has started).
///
/// # Safety
/// Called by the JVM with a valid `json` string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_AndroidNotifier_nativeOnAction(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    json: *mut std::ffi::c_void,
) -> u8 {
    let Some(tx) = RESPONSES.get() else { return 0 };
    let raw = json as jni::sys::jobject;
    let text = gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default();
    match accord_notify::parse_android_action(&text) {
        Some(r) => u8::from(tx.send(r).is_ok()),
        None => {
            tracing::warn!("unrecognised notification action");
            1
        }
    }
}

/// `ShareBridge.nativeOnShare(String json)`: another app shared text or files to Accord.
/// Returns whether the UI took it (otherwise Java keeps it until the UI subscribes).
///
/// # Safety
/// Called by the JVM with a valid `json` string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_ShareBridge_nativeOnShare(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    json: *mut std::ffi::c_void,
) -> u8 {
    let raw = json as jni::sys::jobject;
    let text = gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default();
    match accord_app::os::SharePayload::parse(&text) {
        Some(p) => u8::from(accord_app::os::deliver_share(p)),
        None => 1, // Nothing usable: drop it.
    }
}

/// `LinkBridge.nativeOnLink(String url)`: a Matrix link opened from another app.
///
/// # Safety
/// Called by the JVM with a valid `url` string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_LinkBridge_nativeOnLink(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    url: *mut std::ffi::c_void,
) -> u8 {
    let raw = url as jni::sys::jobject;
    let text = gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default();
    // Not a Matrix link: nothing to do, but don't queue it either.
    accord_app::os::deliver_link(&text);
    1
}

/// `AppLock.nativeOnUnlockResult(boolean ok)`: the biometric prompt's outcome.
///
/// # Safety
/// Called by the JVM.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_AppLock_nativeOnUnlockResult(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    ok: u8,
) {
    accord_app::os::deliver_unlock(ok != 0);
}

/// `NetworkMonitor.nativeOnNetwork(boolean online)`: connectivity changed.
///
/// # Safety
/// Called by the JVM.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_NetworkMonitor_nativeOnNetwork(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    online: u8,
) {
    let online = online != 0;
    accord_app::os::deliver_network(online);
    if online {
        if let Some((mgr, rt)) = BACKEND.get() {
            let mgr = mgr.clone();
            rt.spawn(async move { mgr.resume_send_queues().await });
        }
    }
}

/// `SendQueueJob.nativeFlush()`: back online after Accord was closed; resume the send queues
/// and give them time to deliver.
///
/// # Safety
/// Called by the JVM on a worker thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_SendQueueJob_nativeFlush(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) -> u8 {
    let Some((mgr, rt)) = BACKEND.get() else { return 0 };
    let mgr = mgr.clone();
    rt.block_on(async move {
        mgr.resume_send_queues().await;
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    });
    1
}

/// `MediaPickerActivity.nativeOnMedia(String json)`: photos / videos to preview and send.
///
/// # Safety
/// Called by the JVM with a valid `json` string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_MediaPickerActivity_nativeOnMedia(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    json: *mut std::ffi::c_void,
) -> u8 {
    let raw = json as jni::sys::jobject;
    let text = gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default();
    accord_app::os::deliver_media(&text);
    1
}

/// `CallActivity.nativeFromWidget(long id, String json)`: Element Call → widget driver.
///
/// # Safety
/// Called by the JVM with a valid `json` string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_CallActivity_nativeFromWidget(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    id: i64,
    json: *mut std::ffi::c_void,
) {
    let raw = json as jni::sys::jobject;
    let text = gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default();
    accord_app::os::call_from_widget(id, text);
}

/// `CallActivity.nativeCallEnded(long id)`: the call screen closed.
///
/// # Safety
/// Called by the JVM.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_CallActivity_nativeCallEnded(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    id: i64,
) {
    accord_app::os::call_ended(id);
}
