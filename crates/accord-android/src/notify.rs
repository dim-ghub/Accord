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

/// Ask for the notification permission and create the channels.
fn request_permission() -> Result<(), String> {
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

/// Install the Android notification sink on `mgr` and start routing user actions.
pub fn install(mgr: &Arc<AccountManager>, backend: &accord_core::Backend) {
    let (sink, mut commands) = ChannelSink::new();
    mgr.set_notification_sink(Arc::new(sink));
    backend.spawn(async move {
        while let Some(cmd) = commands.recv().await {
            if let Err(e) = run(&cmd) {
                tracing::warn!("android notification: {e}");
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
    backend.spawn(accord_notify::pump_responses(mgr.clone(), rx));

    if let Err(e) = request_permission() {
        tracing::warn!("notification permission: {e}");
    }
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
