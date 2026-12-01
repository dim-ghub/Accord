package dev.accord;

import android.content.Intent;
import android.net.Uri;

import java.util.ArrayList;

/** `matrix:` and `https://matrix.to/#/…` links opened in Accord from other apps. */
public final class LinkBridge {
    private static final ArrayList<String> sPending = new ArrayList<>();

    private LinkBridge() {}

    /** Open a Matrix link in the UI; false when it isn't listening yet. */
    static native boolean nativeOnLink(String url);

    /** Whether `intent` opens a link in Accord; if so, hand it to the UI (or queue it). */
    public static boolean handle(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) return false;
        Uri data = intent.getData();
        if (data == null) return false;
        String url = data.toString();
        // Consume it so a configuration change doesn't open it again.
        intent.setAction(Intent.ACTION_MAIN);
        boolean handled = false;
        try {
            handled = nativeOnLink(url);
        } catch (UnsatisfiedLinkError ignored) {
        }
        if (!handled) {
            synchronized (sPending) {
                sPending.add(url);
            }
        }
        return true;
    }

    /** Links that arrived before the UI was ready, one per line. */
    public static String drainPending() {
        synchronized (sPending) {
            String out = String.join("\n", sPending);
            sPending.clear();
            return out;
        }
    }
}
