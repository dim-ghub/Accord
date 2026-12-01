package dev.accord;

import android.app.Activity;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.CancellationSignal;

/** Fingerprint / face (or the device's screen lock) to unlock Accord's app lock. */
public final class AppLock {
    private static final int AUTHENTICATORS =
            BiometricManager.Authenticators.BIOMETRIC_STRONG | BiometricManager.Authenticators.DEVICE_CREDENTIAL;

    private AppLock() {}

    /** The prompt's outcome: true when the person authenticated. */
    static native void nativeOnUnlockResult(boolean ok);

    /** Whether biometrics or a screen lock can be used. */
    public static boolean available(Activity activity) {
        BiometricManager bm = activity.getSystemService(BiometricManager.class);
        return bm != null && bm.canAuthenticate(AUTHENTICATORS) == BiometricManager.BIOMETRIC_SUCCESS;
    }

    /** Show the system prompt; the result arrives through nativeOnUnlockResult. */
    public static boolean authenticate(Activity activity) {
        if (!available(activity)) return false;
        activity.runOnUiThread(() -> {
            BiometricPrompt prompt = new BiometricPrompt.Builder(activity)
                    .setTitle("Unlock Accord")
                    .setSubtitle("Confirm it's you")
                    .setAllowedAuthenticators(AUTHENTICATORS)
                    .build();
            prompt.authenticate(new CancellationSignal(), activity.getMainExecutor(),
                    new BiometricPrompt.AuthenticationCallback() {
                        @Override
                        public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult result) {
                            report(true);
                        }

                        @Override
                        public void onAuthenticationError(int code, CharSequence message) {
                            report(false);
                        }
                    });
        });
        return true;
    }

    private static void report(boolean ok) {
        try {
            nativeOnUnlockResult(ok);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }
}
