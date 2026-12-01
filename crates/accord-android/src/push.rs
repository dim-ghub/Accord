//! UnifiedPush on Android: each account registers its own instance (token = account id) with
//! the installed distributor through `dev.accord.UnifiedPush`; endpoints become Matrix pushers
//! and pushes are fetched, decrypted and shown by [`AccountManager::handle_push`].

use std::{
    collections::HashSet,
    str::FromStr,
    sync::{Arc, Mutex, OnceLock},
};

use accord_core::{AccountId, AccountManager, AccountState, BackendEvent, PushPayload};
use gpui_mobile::android::jni as gjni;
use jni::objects::{JObject, JValue};

const HELPER: &str = "dev.accord.UnifiedPush";
/// The Matrix pusher `app_id` for Accord on Android.
pub const APP_ID: &str = "dev.accord.Accord.android";
const DEVICE_NAME: &str = "Accord (Android)";

struct State {
    mgr: Arc<AccountManager>,
    rt: tokio::runtime::Handle,
    /// Tokens already sent to the distributor in this process.
    asked: Mutex<HashSet<String>>,
}

static STATE: OnceLock<State> = OnceLock::new();

/// `UnifiedPush.endpoint(ctx, token)`: the saved endpoint, or "".
fn saved_endpoint(token: &str) -> Result<String, String> {
    gjni::with_env(|env| {
        let ctx = gjni::activity(env)?;
        let class = gjni::find_app_class(env, HELPER)?;
        let t = env.new_string(token).map_err(|e| e.to_string())?;
        let v = env
            .call_static_method(
                &class,
                jni::jni_str!("endpoint"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&ctx), JValue::Object(&t)],
            )
            .and_then(|v| v.l())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
        Ok(gjni::get_string(env, &v))
    })
}

/// `UnifiedPush.register(ctx, token, description)`; false when no distributor is installed.
fn ask_distributor(token: &str, description: &str) -> Result<bool, String> {
    gjni::with_env(|env| {
        let ctx = gjni::activity(env)?;
        let class = gjni::find_app_class(env, HELPER)?;
        let t = env.new_string(token).map_err(|e| e.to_string())?;
        let d = env.new_string(description).map_err(|e| e.to_string())?;
        env.call_static_method(
            &class,
            jni::jni_str!("register"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z"),
            &[JValue::Object(&ctx), JValue::Object(&t), JValue::Object(&d)],
        )
        .and_then(|v| v.z())
        .map_err(|e| {
            env.exception_describe();
            env.exception_clear();
            e.to_string()
        })
    })
}

/// Make sure a signed-in account has a pusher: reuse the saved endpoint, else ask the
/// distributor for one (it answers through `nativeOnEndpoint`).
fn ensure_account(state: &'static State, id: AccountId, label: String) {
    let token = id.to_string();
    match saved_endpoint(&token) {
        Ok(endpoint) if !endpoint.is_empty() => {
            state.rt.spawn(async move {
                if let Err(e) = state.mgr.set_unifiedpush_endpoint(id, &endpoint, APP_ID, DEVICE_NAME).await {
                    tracing::warn!(account = %id, "pusher registration failed: {e}");
                }
            });
        }
        _ => {
            if state.asked.lock().map(|mut a| a.insert(token.clone())).unwrap_or(false) {
                match ask_distributor(&token, &format!("Accord · {label}")) {
                    Ok(true) => {}
                    Ok(false) => tracing::info!("no UnifiedPush distributor installed; push is off"),
                    Err(e) => tracing::warn!("UnifiedPush register: {e}"),
                }
            }
        }
    }
}

/// Start UnifiedPush for every signed-in account, now and whenever one comes online.
pub fn install(mgr: &Arc<AccountManager>, backend: &accord_core::Backend) {
    if STATE.get().is_some() {
        return; // Already running (a push started the backend before the UI).
    }
    let state = STATE.get_or_init(|| State {
        mgr: mgr.clone(),
        rt: backend.handle(),
        asked: Mutex::new(HashSet::new()),
    });
    for s in mgr.summaries() {
        if matches!(s.state, AccountState::Syncing) {
            ensure_account(state, s.meta.id, s.meta.label.clone());
        }
    }
    let mut events = mgr.subscribe();
    backend.spawn(async move {
        loop {
            match events.recv().await {
                Ok(BackendEvent::AccountStateChanged { account, state: AccountState::Syncing }) => {
                    let label = state
                        .mgr
                        .summaries()
                        .into_iter()
                        .find(|s| s.meta.id == account)
                        .map(|s| s.meta.label)
                        .unwrap_or_default();
                    ensure_account(state, account, label);
                }
                Ok(BackendEvent::AccountsChanged) => forget_removed_accounts(state),
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
    });
}

/// Accounts that were signed out: drop their UnifiedPush instance and registration (the
/// server removed their pushers with the session).
fn forget_removed_accounts(state: &'static State) {
    let current: HashSet<String> = state.mgr.summaries().iter().map(|s| s.meta.id.to_string()).collect();
    let data = state.mgr.config().paths.data.clone();
    let mut regs = accord_core::PushRegistrations::load(&data);
    let removed: Vec<String> = regs.accounts.keys().filter(|k| !current.contains(*k)).cloned().collect();
    if removed.is_empty() {
        return;
    }
    for token in &removed {
        regs.accounts.remove(token);
        if let Ok(mut asked) = state.asked.lock() {
            asked.remove(token);
        }
        let res = gjni::with_env(|env| {
            let ctx = gjni::activity(env)?;
            let class = gjni::find_app_class(env, HELPER)?;
            let t = env.new_string(token).map_err(|e| e.to_string())?;
            env.call_static_method(
                &class,
                jni::jni_str!("unregister"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
                &[JValue::Object(&ctx), JValue::Object(&t)],
            )
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = res {
            tracing::warn!("UnifiedPush unregister: {e}");
        }
    }
    if let Err(e) = regs.save(&data) {
        tracing::warn!("saving push registrations: {e}");
    }
}

fn jstring(raw: *mut std::ffi::c_void) -> String {
    let raw = raw as jni::sys::jobject;
    gjni::with_env(|env| {
        let obj = unsafe { JObject::from_raw(env, raw) };
        Ok(gjni::get_string(env, &obj))
    })
    .unwrap_or_default()
}

/// `UnifiedPushReceiver.nativeOnEndpoint(token, endpoint)`.
///
/// # Safety
/// Called by the JVM with valid string references.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_UnifiedPushReceiver_nativeOnEndpoint(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    token: *mut std::ffi::c_void,
    endpoint: *mut std::ffi::c_void,
) -> u8 {
    let Some(state) = STATE.get() else { return 0 };
    let (token, endpoint) = (jstring(token), jstring(endpoint));
    let Ok(id) = AccountId::from_str(&token) else { return 1 };
    state.rt.spawn(async move {
        if let Err(e) = state.mgr.set_unifiedpush_endpoint(id, &endpoint, APP_ID, DEVICE_NAME).await {
            tracing::warn!(account = %id, "pusher registration failed: {e}");
        }
    });
    1
}

/// `UnifiedPushReceiver.nativeOnUnregistered(token)`.
///
/// # Safety
/// Called by the JVM with a valid string reference.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_UnifiedPushReceiver_nativeOnUnregistered(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    token: *mut std::ffi::c_void,
) -> u8 {
    let Some(state) = STATE.get() else { return 0 };
    let Ok(id) = AccountId::from_str(&jstring(token)) else { return 1 };
    if let Ok(mut asked) = state.asked.lock() {
        asked.remove(&id.to_string());
    }
    state.rt.spawn(async move {
        if let Err(e) = state.mgr.clear_unifiedpush_endpoint(id).await {
            tracing::warn!(account = %id, "removing the pusher failed: {e}");
        }
    });
    1
}

/// Fetch, decrypt and show a pushed event, waiting at most `wait` for it (the receiver keeps
/// the process alive that long).
fn handle_message(token: String, bytes: Vec<u8>, wait: std::time::Duration) -> bool {
    let Some(state) = STATE.get() else { return false };
    let account = AccountId::from_str(&token).ok();
    let payload = match PushPayload::parse(&bytes) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("unreadable push: {e}");
            return true;
        }
    };
    let res = state.rt.block_on(async move { tokio::time::timeout(wait, state.mgr.handle_push(account, &payload)).await });
    match res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("push handling failed: {e}"),
        Err(_) => tracing::warn!("push handling timed out"),
    }
    true
}

/// `UnifiedPushReceiver.nativeHandleMessage(token, bytes)`: like `nativeOnMessage` but blocks
/// until the notification is posted (≤ 8 s). Called on a worker thread under `goAsync()`.
///
/// # Safety
/// Called by the JVM with valid string and byte array references.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_UnifiedPushReceiver_nativeHandleMessage(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    token: *mut std::ffi::c_void,
    message: *mut std::ffi::c_void,
) -> u8 {
    if STATE.get().is_none() {
        return 0;
    }
    let token = jstring(token);
    let raw = message as jni::sys::jobject;
    let bytes = gjni::with_env(|env| {
        let arr = unsafe { jni::objects::JByteArray::from_raw(env, raw as jni::sys::jbyteArray) };
        env.convert_byte_array(&arr).map_err(|e| e.to_string())
    })
    .unwrap_or_default();
    u8::from(handle_message(token, bytes, std::time::Duration::from_secs(8)))
}

/// `UnifiedPushReceiver.nativeOnMessage(token, bytes)`: fetch, decrypt and show the event.
///
/// # Safety
/// Called by the JVM with valid string and byte array references.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_UnifiedPushReceiver_nativeOnMessage(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    token: *mut std::ffi::c_void,
    message: *mut std::ffi::c_void,
) -> u8 {
    let Some(state) = STATE.get() else { return 0 };
    let account = AccountId::from_str(&jstring(token)).ok();
    let raw = message as jni::sys::jobject;
    let bytes = gjni::with_env(|env| {
        let arr = unsafe { jni::objects::JByteArray::from_raw(env, raw as jni::sys::jbyteArray) };
        env.convert_byte_array(&arr).map_err(|e| e.to_string())
    })
    .unwrap_or_default();
    let payload = match PushPayload::parse(&bytes) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("unreadable push: {e}");
            return 1;
        }
    };
    state.rt.spawn(async move {
        if let Err(e) = state.mgr.handle_push(account, &payload).await {
            tracing::warn!("push handling failed: {e}");
        }
    });
    1
}
