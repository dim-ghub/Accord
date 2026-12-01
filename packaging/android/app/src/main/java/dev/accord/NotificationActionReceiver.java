package dev.accord;

import android.app.RemoteInput;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;

import org.json.JSONException;
import org.json.JSONObject;

/** Inline Reply, Mark as read and swipe-away on Accord's notifications. */
public class NotificationActionReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context ctx, Intent intent) {
        String json = intent.getStringExtra(AndroidNotifier.EXTRA_ACTION);
        if (json == null) return;
        try {
            JSONObject a = new JSONObject(json);
            if ("reply".equals(a.optString("action"))) {
                Bundle results = RemoteInput.getResultsFromIntent(intent);
                CharSequence text = results == null ? null : results.getCharSequence(AndroidNotifier.KEY_REPLY);
                if (text == null || text.toString().trim().isEmpty()) return;
                a.put("text", text.toString());
            }
            final String action = a.toString();
            String kind = a.optString("action");
            boolean needsBackend = "reply".equals(kind) || "read".equals(kind);
            boolean running = false;
            try {
                running = AndroidNotifier.nativeOnAction(action);
            } catch (UnsatisfiedLinkError e) {
                // Not loaded in this process.
            }
            if (running) return;
            if (needsBackend && Headless.ensureStarted(ctx)) {
                // The app isn't open: start the backend and finish the reply / read receipt
                // before letting the process go.
                Headless.runAsync(this, () -> AndroidNotifier.nativeHandleAction(action));
            } else {
                AndroidNotifier.deliver(ctx, action);
            }
        } catch (JSONException e) {
            Log.w("AccordNotifier", "bad notification action", e);
        }
    }
}
