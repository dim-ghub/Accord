//! Starting Accord without its activity, when a push arrives while the app isn't running.
//!
//! `dev.accord.Headless.ensureStarted` loads the library and calls [`nativeStart`] with the
//! application `Context`: we point `ndk_context` at it (the keyring and the JNI helpers need
//! one), start the backend and install the notification sink and push handling. When the
//! activity starts later in the same process, `GpuiActivity` calls `nativeReleaseContext`
//! first (android-activity sets `ndk_context` itself and asserts it was empty), and
//! `android_main` takes the running backend over from [`crate::android::PENDING_BOOT`].

use std::sync::atomic::{AtomicBool, Ordering};

use jni::objects::JObject;

/// Whether `ndk_context` currently holds our application context (not the activity's).
static HEADLESS_CONTEXT: AtomicBool = AtomicBool::new(false);
/// Whether a backend has been started in this process (headless or by the UI).
static STARTED: AtomicBool = AtomicBool::new(false);

/// Called by `android_main`: the UI owns the backend from now on.
pub fn mark_started() {
    STARTED.store(true, Ordering::SeqCst);
}

/// `Headless.nativeStart(Context appContext, String filesDir, String cacheDir)`.
///
/// # Safety
/// Called by the JVM on its main thread with valid references.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_Headless_nativeStart(
    env: *mut jni::sys::JNIEnv,
    _class: *mut std::ffi::c_void,
    context: *mut std::ffi::c_void,
    files_dir: *mut std::ffi::c_void,
    cache_dir: *mut std::ffi::c_void,
) -> u8 {
    if STARTED.load(Ordering::SeqCst) {
        return 1;
    }
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(env) };
    let outcome = unowned
        .with_env(|env| -> Result<(*mut std::ffi::c_void, *mut std::ffi::c_void, String, String), jni::errors::Error> {
            let vm = env.get_java_vm()?;
            let ctx = unsafe { JObject::from_raw(env, context as jni::sys::jobject) };
            let global = env.new_global_ref(&ctx)?;
            let files = unsafe { JObject::from_raw(env, files_dir as jni::sys::jobject) };
            let cache = unsafe { JObject::from_raw(env, cache_dir as jni::sys::jobject) };
            let files = gpui_mobile::android::jni::get_string(env, &files);
            let cache = gpui_mobile::android::jni::get_string(env, &cache);
            // Leaked on purpose: ndk_context (and the keyring) keep using it.
            Ok((vm.get_raw().cast(), global.into_raw().cast(), files, cache))
        })
        .into_outcome();
    let (vm, ctx, files, cache) = match outcome {
        jni::Outcome::Ok(v) => v,
        _ => return 0,
    };
    crate::android::logging();
    unsafe { ndk_context::initialize_android_context(vm, ctx) };
    HEADLESS_CONTEXT.store(true, Ordering::SeqCst);

    let paths = accord_core::Paths::new(
        std::path::Path::new(&files).join("accord"),
        std::path::Path::new(&cache).join("accord"),
    );
    match crate::android::start_with(paths) {
        Ok(boot) => {
            crate::notify::install(&boot.mgr, &boot.backend);
            crate::push::install(&boot.mgr, &boot.backend);
            STARTED.store(true, Ordering::SeqCst);
            if let Ok(mut slot) = crate::android::PENDING_BOOT.lock() {
                *slot = Some(boot);
            }
            tracing::info!("started in the background for a push");
            1
        }
        Err(e) => {
            tracing::warn!("couldn't start in the background: {e:#}");
            0
        }
    }
}

/// `Headless.nativeReleaseContext()`: the activity is about to start and set its own context.
///
/// # Safety
/// Called by the JVM.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_accord_Headless_nativeReleaseContext(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
) {
    if HEADLESS_CONTEXT.swap(false, Ordering::SeqCst) {
        unsafe { ndk_context::release_android_context() };
    }
}
