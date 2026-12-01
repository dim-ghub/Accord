package dev.accord;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.util.Log;

/** Endpoints and push messages from the UnifiedPush distributor. */
public class UnifiedPushReceiver extends BroadcastReceiver {
    private static final String TAG = "AccordPush";

    /** A new endpoint for an account (token); false when the native side isn't running. */
    static native boolean nativeOnEndpoint(String token, String endpoint);
    /** The distributor dropped an account's endpoint. */
    static native boolean nativeOnUnregistered(String token);
    /** A push for an account: the Matrix gateway's JSON. */
    static native boolean nativeOnMessage(String token, byte[] message);
    /** Same, but returns once the notification is posted (≤ 8 s). */
    static native boolean nativeHandleMessage(String token, byte[] message);

    @Override
    public void onReceive(Context ctx, Intent intent) {
        String action = intent.getAction();
        String token = intent.getStringExtra("token");
        if (action == null || token == null) return;
        try {
            switch (action) {
                case UnifiedPush.ACTION_NEW_ENDPOINT: {
                    String endpoint = intent.getStringExtra("endpoint");
                    if (endpoint == null) return;
                    // Kept for the next start too: Rust registers the pusher from it.
                    UnifiedPush.saveEndpoint(ctx, token, endpoint);
                    try {
                        nativeOnEndpoint(token, endpoint);
                    } catch (UnsatisfiedLinkError e) {
                        // Not running: registered from the saved endpoint at the next start.
                    }
                    break;
                }
                case UnifiedPush.ACTION_UNREGISTERED:
                    UnifiedPush.saveEndpoint(ctx, token, "");
                    try {
                        nativeOnUnregistered(token);
                    } catch (UnsatisfiedLinkError e) {
                        // Not running.
                    }
                    break;
                case UnifiedPush.ACTION_REGISTRATION_FAILED:
                    Log.w(TAG, "registration failed: " + intent.getStringExtra("reason"));
                    break;
                case UnifiedPush.ACTION_MESSAGE: {
                    byte[] bytes = intent.getByteArrayExtra("bytesMessage");
                    if (bytes == null) {
                        String m = intent.getStringExtra("message");
                        if (m != null) bytes = m.getBytes(java.nio.charset.StandardCharsets.UTF_8);
                    }
                    UnifiedPush.acknowledge(ctx, token, intent.getStringExtra("id"));
                    if (bytes == null) break;
                    final byte[] message = bytes;
                    // Not running: start the backend without the UI, then fetch, decrypt and
                    // notify on a worker thread while the receiver keeps the process alive.
                    if (Headless.ensureStarted(ctx)) {
                        Headless.runAsync(this, () -> nativeHandleMessage(token, message));
                    }
                    break;
                }
                default:
                    break;
            }
        } catch (UnsatisfiedLinkError e) {
            // The app isn't running in this process: the endpoint is saved for the next start.
            Log.i(TAG, "native side not loaded for " + action);
        }
    }
}
