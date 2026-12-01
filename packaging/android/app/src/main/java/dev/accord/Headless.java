package dev.accord;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.util.Log;

/**
 * Starts Accord's Rust backend without the activity, for a push or a notification action
 * that arrives while the app isn't running. Everything here runs on the main thread, as do
 * Activity.onCreate and broadcast receivers, so the activity/headless hand-over can't race.
 */
public final class Headless {
    private static final String TAG = "AccordHeadless";
    private static boolean sLoaded = false;
    private static boolean sStarted = false;
    /** Set by GpuiActivity before NativeActivity starts: from then on the UI owns the backend. */
    private static boolean sActivityStarted = false;

    private Headless() {}

    static native boolean nativeStart(Context appContext, String filesDir, String cacheDir);
    static native void nativeReleaseContext();

    /** Make sure the backend runs in this process; false if it couldn't start. */
    public static synchronized boolean ensureStarted(Context ctx) {
        if (sActivityStarted || sStarted) return true;
        try {
            if (!sLoaded) {
                System.loadLibrary("accord_android");
                sLoaded = true;
            }
            Context app = ctx.getApplicationContext();
            sStarted = nativeStart(app, app.getFilesDir().getAbsolutePath(), app.getCacheDir().getAbsolutePath());
        } catch (UnsatisfiedLinkError e) {
            Log.w(TAG, "couldn't load the native library", e);
        }
        return sStarted;
    }

    /** Called by GpuiActivity.onCreate before NativeActivity initialises its own context. */
    public static synchronized void onActivityStarting() {
        sActivityStarted = true;
        if (sStarted) {
            try {
                nativeReleaseContext();
            } catch (UnsatisfiedLinkError ignored) {
            }
        }
    }

    /** Run `work` on a worker thread while keeping the receiver (and process) alive. */
    public static void runAsync(BroadcastReceiver receiver, Runnable work) {
        final BroadcastReceiver.PendingResult pending = receiver.goAsync();
        new Thread(() -> {
            try {
                work.run();
            } catch (Throwable t) {
                Log.w(TAG, "background work failed", t);
            } finally {
                pending.finish();
            }
        }, "accord-push").start();
    }
}
