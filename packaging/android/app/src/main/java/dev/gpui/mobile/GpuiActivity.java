// From gpui-mobile (https://github.com/longbridge/gpui-mobile), Apache-2.0. The Rust side
// (crates/gpui-mobile) binds to these class names, so they keep their package.
package dev.gpui.mobile;

import android.app.NativeActivity;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.media.AudioManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.view.KeyEvent;
import android.window.BackEvent;
import android.window.OnBackAnimationCallback;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

import androidx.core.splashscreen.SplashScreen;

/**
 * Custom Activity extending NativeActivity that integrates with the
 * AndroidX SplashScreen API.
 *
 * On API 31+ the system splash screen is displayed automatically via theme
 * attributes. On API 26-30 the AndroidX compat library emulates the same
 * behavior using the theme's windowBackground drawable.
 *
 * The splash screen is held visible until the Rust native library signals
 * that initialization is complete by setting NATIVE_INITIALIZED to true
 * (see src/android/jni.rs). This prevents the user from seeing an empty
 * or partially-rendered surface during startup.
 *
 * Also handles:
 * - Deep link intents (onNewIntent)
 * - Volume key routing to the MUSIC audio stream
 * - Media button events via MediaSessionCompat
 */
public class GpuiActivity extends GpuiInputActivity {

    /** Whether the native .so has been loaded via System.loadLibrary. */
    private static volatile boolean sNativeLibLoaded = false;

    /** Android 13+/14+ predictive back callback, registered only while in-app back is available. */
    private Object mBackCallback = null;
    private boolean mBackRegistered = false;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        // Install the splash screen BEFORE calling super.onCreate().
        // This is required by the AndroidX SplashScreen API.
        SplashScreen splash = SplashScreen.installSplashScreen(this);

        // NativeActivity loads the .so via dlopen (loadNativeCode), which does
        // NOT register JNI symbols with the classloader. We must call
        // System.loadLibrary() ourselves so that JNI can resolve our native
        // methods. Reading the library name from the manifest meta-data ensures
        // we stay in sync with the nativeLibraryName placeholder.
        if (!sNativeLibLoaded) {
            try {
                ActivityInfo ai = getPackageManager().getActivityInfo(
                        getComponentName(), PackageManager.GET_META_DATA);
                String libName = ai.metaData.getString("android.app.lib_name");
                if (libName != null) {
                    System.loadLibrary(libName);
                    sNativeLibLoaded = true;
                }
            } catch (PackageManager.NameNotFoundException e) {
                // Shouldn't happen — we're querying our own activity.
            } catch (UnsatisfiedLinkError e) {
                // Library may already be loaded by NativeActivity; that's fine.
                sNativeLibLoaded = true;
            }
        }

        // Keep the splash screen visible until the native side signals readiness.
        splash.setKeepOnScreenCondition(() -> !isNativeReady());

        // If a push started Accord's backend in the background, hand its Android context back
        // before NativeActivity sets the activity's (it must not be set twice).
        dev.accord.Headless.onActivityStarting();

        // Route volume keys to the MUSIC stream so they control media volume
        // rather than the ringer/notification volume.
        setVolumeControlStream(AudioManager.STREAM_MUSIC);

        super.onCreate(savedInstanceState);
        handleNotificationIntent(getIntent());
        dev.accord.ShareBridge.handle(this, getIntent());
        dev.accord.LinkBridge.handle(getIntent());

        if (Build.VERSION.SDK_INT >= 34) {
            mBackCallback = new OnBackAnimationCallback() {
                @Override
                public void onBackStarted(BackEvent backEvent) {
                    try {
                        nativeOnBackStarted(backEvent.getSwipeEdge());
                    } catch (UnsatisfiedLinkError ignored) {}
                }

                @Override
                public void onBackProgressed(BackEvent backEvent) {
                    try {
                        nativeOnBackProgressed(backEvent.getProgress(), backEvent.getSwipeEdge());
                    } catch (UnsatisfiedLinkError ignored) {}
                }

                @Override
                public void onBackCancelled() {
                    try {
                        nativeOnBackCancelled();
                    } catch (UnsatisfiedLinkError ignored) {}
                }

                @Override
                public void onBackInvoked() {
                    try {
                        nativeOnBackInvoked();
                    } catch (UnsatisfiedLinkError ignored) {}
                }
            };
        } else if (Build.VERSION.SDK_INT == 33) {
            mBackCallback = (OnBackInvokedCallback) () -> {
                try {
                    nativeOnBackInvoked();
                } catch (UnsatisfiedLinkError ignored) {}
            };
        }
    }

    /**
     * Enable or disable the in-app predictive back callback.
     * When disabled (at the root screen), Android plays its native predictive back-to-home animation.
     */
    public void setBackCallbackEnabled(final boolean enabled) {
        if (Build.VERSION.SDK_INT < 33 || mBackCallback == null) {
            return;
        }
        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed()) {
                return;
            }
            OnBackInvokedDispatcher dispatcher = getOnBackInvokedDispatcher();
            if (enabled && !mBackRegistered) {
                dispatcher.registerOnBackInvokedCallback(
                        OnBackInvokedDispatcher.PRIORITY_OVERLAY,
                        (OnBackInvokedCallback) mBackCallback);
                mBackRegistered = true;
                Log.i("GpuiActivity", "Predictive back callback REGISTERED (PRIORITY_OVERLAY)");
            } else if (!enabled && mBackRegistered) {
                dispatcher.unregisterOnBackInvokedCallback((OnBackInvokedCallback) mBackCallback);
                mBackRegistered = false;
                Log.i("GpuiActivity", "Predictive back callback UNREGISTERED (back-to-home)");
            }
        });
    }

    /**
     * Check if the native library is fully initialized.
     * Returns false if the .so hasn't been loaded yet or if
     * NATIVE_INITIALIZED hasn't been set to true.
     */
    private boolean isNativeReady() {
        if (!sNativeLibLoaded) {
            return false;
        }
        try {
            return nativeIsInitialized();
        } catch (UnsatisfiedLinkError e) {
            return false;
        }
    }

    /**
     * Intercept key events to handle volume and media buttons.
     *
     * NativeActivity normally forwards ALL key events to the native side,
     * which means volume keys would be consumed by the Rust event loop
     * without actually adjusting the system volume. We intercept them here
     * and let the system handle them instead.
     */
    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        int keyCode = event.getKeyCode();
        switch (keyCode) {
            case KeyEvent.KEYCODE_VOLUME_UP:
            case KeyEvent.KEYCODE_VOLUME_DOWN:
            case KeyEvent.KEYCODE_VOLUME_MUTE:
                // Let the system handle volume keys (adjusts STREAM_MUSIC).
                // Don't pass to NativeActivity's native input handler.
                return super.dispatchKeyEvent(event);

            case KeyEvent.KEYCODE_MEDIA_PLAY:
            case KeyEvent.KEYCODE_MEDIA_PAUSE:
            case KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE:
            case KeyEvent.KEYCODE_MEDIA_NEXT:
            case KeyEvent.KEYCODE_MEDIA_PREVIOUS:
            case KeyEvent.KEYCODE_MEDIA_STOP:
            case KeyEvent.KEYCODE_HEADSETHOOK:
                // Route media buttons through the MediaSession.
                // MediaButtonReceiver will dispatch to our session callback.
                return super.dispatchKeyEvent(event);

            default:
                return super.dispatchKeyEvent(event);
        }
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
    }

    /**
     * Handle new intents delivered to this singleTask activity.
     *
     * When the app is already running and a deeplink is opened
     * (e.g. `adb shell am start -d gpui://video_player`), this method
     * receives the new intent. We update the activity's intent and
     * notify the Rust side via JNI.
     */
    /** A tapped Accord notification: hand "open this room" to Rust (or queue it until ready). */
    private void handleNotificationIntent(Intent intent) {
        if (intent == null) return;
        String action = intent.getStringExtra(dev.accord.AndroidNotifier.EXTRA_ACTION);
        if (action != null) {
            intent.removeExtra(dev.accord.AndroidNotifier.EXTRA_ACTION);
            dev.accord.AndroidNotifier.deliver(this, action);
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleNotificationIntent(intent);
        if (dev.accord.ShareBridge.handle(this, intent)) {
            return;
        }
        if (dev.accord.LinkBridge.handle(intent)) {
            return;
        }

        Uri data = intent.getData();
        if (data != null) {
            String url = data.toString();
            Log.i("GpuiActivity", "onNewIntent deeplink: " + url);
            try {
                nativeOnDeepLink(url);
            } catch (UnsatisfiedLinkError e) {
                Log.w("GpuiActivity", "nativeOnDeepLink not available yet");
            }
        }
    }

    /**
     * JNI bridge to check if the Rust NATIVE_INITIALIZED flag is set.
     */
    private static native boolean nativeIsInitialized();

    /**
     * JNI bridge to notify Rust of an incoming deeplink URL.
     */
    private static native void nativeOnDeepLink(String url);

    /** Predictive back gesture JNI bridges (Android 13+/14+). */
    private static native void nativeOnBackStarted(int swipeEdge);
    private static native void nativeOnBackProgressed(float progress, int swipeEdge);
    private static native void nativeOnBackCancelled();
    private static native void nativeOnBackInvoked();
}
