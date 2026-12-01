package dev.accord;

import android.Manifest;
import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationChannelGroup;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.app.RemoteInput;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.drawable.Icon;
import android.os.Build;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.ArrayList;

/**
 * Posts Accord's message notifications (one MessagingStyle conversation per room, with inline
 * Reply and Mark as read) and hands what the user does with them back to Rust.
 *
 * Rust (crates/accord-android) calls {@link #show} / {@link #dismiss} with JSON built by
 * accord-notify's android_payload. Taps, replies and "Mark as read" come back through
 * {@link #deliver}, which calls the native side if it is running and queues the action
 * otherwise (the app drains the queue with {@link #drainPending} once it has started).
 */
public final class AndroidNotifier {
    private static final String TAG = "AccordNotifier";

    public static final String CH_MESSAGES = "accord_messages";
    public static final String CH_MENTIONS = "accord_mentions";
    public static final String CH_CALLS = "accord_calls";
    public static final String CH_BACKGROUND = "accord_background";

    /** RemoteInput result key for inline replies. */
    public static final String KEY_REPLY = "accord_reply";
    /** Intent extra carrying an action's JSON (open / reply / read / dismiss). */
    public static final String EXTRA_ACTION = "dev.accord.NOTIFICATION_ACTION";

    private static final ArrayList<String> sPending = new ArrayList<>();

    private AndroidNotifier() {}

    /** Called by Rust when the user acts on a notification; false when nothing handled it. */
    static native boolean nativeOnAction(String json);
    /** Same, but returns once the reply is sent / the room is marked read (≤ 8 s). */
    static native boolean nativeHandleAction(String json);

    /** Create the notification channels (idempotent). */
    public static void ensureChannels(Context ctx) {
        NotificationManager nm = ctx.getSystemService(NotificationManager.class);
        if (nm == null) return;
        if (nm.getNotificationChannel(CH_MESSAGES) != null && nm.getNotificationChannel(CH_CALLS) != null) return;
        nm.createNotificationChannelGroup(new NotificationChannelGroup("accord", "Accord"));
        NotificationChannel messages =
                new NotificationChannel(CH_MESSAGES, "Messages", NotificationManager.IMPORTANCE_DEFAULT);
        messages.setDescription("New messages in your rooms");
        NotificationChannel mentions =
                new NotificationChannel(CH_MENTIONS, "Mentions & direct messages", NotificationManager.IMPORTANCE_HIGH);
        mentions.setDescription("When someone mentions you or messages you directly");
        NotificationChannel calls = new NotificationChannel(CH_CALLS, "Calls", NotificationManager.IMPORTANCE_HIGH);
        calls.setDescription("Incoming calls");
        NotificationChannel background =
                new NotificationChannel(CH_BACKGROUND, "Background sync", NotificationManager.IMPORTANCE_MIN);
        background.setDescription("Shown briefly while Accord fetches a new message");
        for (NotificationChannel ch : new NotificationChannel[] {messages, mentions, calls, background}) {
            ch.setGroup("accord");
            nm.createNotificationChannel(ch);
        }
    }

    /** Ask for the notification permission (Android 13+) if it hasn't been granted. */
    public static void requestPermission(Activity activity) {
        ensureChannels(activity);
        if (Build.VERSION.SDK_INT >= 33
                && activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
            activity.runOnUiThread(() ->
                    activity.requestPermissions(new String[] {Manifest.permission.POST_NOTIFICATIONS}, 4711));
        }
    }

    private static int smallIcon(Context ctx) {
        int id = ctx.getResources().getIdentifier("ic_stat_accord", "drawable", ctx.getPackageName());
        return id != 0 ? id : android.R.drawable.stat_notify_chat;
    }

    private static JSONObject action(JSONObject n, String action) throws JSONException {
        JSONObject a = new JSONObject();
        a.put("action", action);
        a.put("account", n.getString("account"));
        a.put("room", n.getString("room"));
        return a;
    }

    private static PendingIntent broadcast(Context ctx, int code, JSONObject action, boolean mutable) {
        Intent i = new Intent(ctx, NotificationActionReceiver.class);
        i.setAction("dev.accord.ACTION_" + code);
        i.putExtra(EXTRA_ACTION, action.toString());
        int flags = PendingIntent.FLAG_UPDATE_CURRENT | (mutable ? PendingIntent.FLAG_MUTABLE : PendingIntent.FLAG_IMMUTABLE);
        return PendingIntent.getBroadcast(ctx, code, i, flags);
    }

    /** Post (or replace) a room's notification from accord-notify's JSON payload. */
    public static void show(Context ctx, String json) {
        try {
            ensureChannels(ctx);
            JSONObject n = new JSONObject(json);
            String tag = n.getString("tag");
            int id = n.getInt("id");
            boolean dm = n.optBoolean("is_dm");
            String title = n.optString("title", "Accord");

            Person me = new Person.Builder().setName("You").setKey("self").build();
            Notification.MessagingStyle style = new Notification.MessagingStyle(me);
            if (!dm) {
                style.setConversationTitle(title);
                style.setGroupConversation(true);
            }
            JSONArray lines = n.optJSONArray("lines");
            String lastBody = "";
            if (lines != null) {
                for (int i = 0; i < lines.length(); i++) {
                    JSONObject l = lines.getJSONObject(i);
                    String sender = l.optString("sender", title);
                    Person p = new Person.Builder().setName(sender).setKey(sender).build();
                    lastBody = l.optString("body");
                    style.addMessage(new Notification.MessagingStyle.Message(lastBody, l.optLong("ts"), p));
                }
            }

            // Tapping opens the room: an activity PendingIntent (no trampolines on Android 12+).
            Intent open = new Intent();
            open.setClassName(ctx, "dev.gpui.mobile.GpuiActivity");
            open.setAction("dev.accord.OPEN_" + id);
            open.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_NEW_TASK);
            open.putExtra(EXTRA_ACTION, action(n, "open").toString());
            PendingIntent tap = PendingIntent.getActivity(
                    ctx, id, open, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);

            int base = id * 4;
            RemoteInput input = new RemoteInput.Builder(KEY_REPLY).setLabel("Reply").build();
            Notification.Action reply = new Notification.Action.Builder(
                            Icon.createWithResource(ctx, android.R.drawable.ic_menu_send),
                            "Reply",
                            broadcast(ctx, base + 1, action(n, "reply"), true))
                    .addRemoteInput(input)
                    .setAllowGeneratedReplies(true)
                    .setSemanticAction(Notification.Action.SEMANTIC_ACTION_REPLY)
                    .build();
            Notification.Action read = new Notification.Action.Builder(
                            Icon.createWithResource(ctx, android.R.drawable.ic_menu_view),
                            "Mark as read",
                            broadcast(ctx, base + 2, action(n, "read"), false))
                    .setSemanticAction(Notification.Action.SEMANTIC_ACTION_MARK_AS_READ)
                    .build();

            Notification.Builder b = new Notification.Builder(ctx, n.optString("channel", CH_MESSAGES))
                    .setSmallIcon(smallIcon(ctx))
                    .setStyle(style)
                    .setContentTitle(title)
                    .setContentText(lastBody)
                    .setSubText(n.optString("subtitle", null))
                    .setColor(0xFF000000 | n.optInt("color", 0x6750A4))
                    .setCategory(Notification.CATEGORY_MESSAGE)
                    .setContentIntent(tap)
                    .setDeleteIntent(broadcast(ctx, base + 3, action(n, "dismiss"), false))
                    .setAutoCancel(true)
                    .setOnlyAlertOnce(false)
                    .setGroup("accord." + n.getString("account"))
                    .setShortcutId(tag)
                    .addAction(reply)
                    .addAction(read);
            if ("call".equals(n.optString("kind"))) {
                // Incoming call: ring over the lock screen and open the room full screen.
                b.setCategory(Notification.CATEGORY_CALL)
                        .setFullScreenIntent(tap, true)
                        .setTimeoutAfter(60_000);
            } else if (n.optBoolean("silent")) {
                b.setChannelId(CH_BACKGROUND).setOnlyAlertOnce(true);
            }
            NotificationManager nm = ctx.getSystemService(NotificationManager.class);
            if (nm != null) nm.notify(tag, id, b.build());
        } catch (JSONException e) {
            Log.w(TAG, "bad notification payload", e);
        } catch (SecurityException e) {
            Log.w(TAG, "notifications not permitted", e);
        }
    }

    /** Remove a room's notification (it was read, here or elsewhere). */
    public static void dismiss(Context ctx, String tag, int id) {
        NotificationManager nm = ctx.getSystemService(NotificationManager.class);
        if (nm != null) nm.cancel(tag, id);
    }

    /** Hand an action to Rust, or keep it until the app has started. */
    public static void deliver(Context ctx, String json) {
        boolean handled = false;
        try {
            handled = nativeOnAction(json);
        } catch (UnsatisfiedLinkError e) {
            // The native library isn't loaded in this process yet.
        }
        if (!handled) {
            synchronized (sPending) {
                sPending.add(json);
            }
        }
    }

    /**
     * Actions that arrived before the native side was ready, one JSON object per line (JSON
     * never contains a raw newline). Called by Rust once it has started.
     */
    public static String drainPending() {
        synchronized (sPending) {
            String out = String.join("\n", sPending);
            sPending.clear();
            return out;
        }
    }
}
