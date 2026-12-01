package dev.accord;

import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;

import java.util.ArrayList;
import java.util.List;

/**
 * A minimal UnifiedPush connector (the AND_3 broadcast protocol), so Accord needs no extra
 * library: each Accord account registers its own instance (token = the account id) with the
 * installed distributor (ntfy, NextPush, Sunup, …). Endpoints and messages arrive in
 * {@link UnifiedPushReceiver}.
 */
public final class UnifiedPush {
    static final String ACTION_REGISTER = "org.unifiedpush.android.distributor.REGISTER";
    static final String ACTION_UNREGISTER = "org.unifiedpush.android.distributor.UNREGISTER";
    static final String ACTION_MESSAGE_ACK = "org.unifiedpush.android.distributor.MESSAGE_ACK";
    static final String ACTION_NEW_ENDPOINT = "org.unifiedpush.android.connector.NEW_ENDPOINT";
    static final String ACTION_MESSAGE = "org.unifiedpush.android.connector.MESSAGE";
    static final String ACTION_REGISTRATION_FAILED = "org.unifiedpush.android.connector.REGISTRATION_FAILED";
    static final String ACTION_UNREGISTERED = "org.unifiedpush.android.connector.UNREGISTERED";

    private static final String PREFS = "accord_unifiedpush";
    private static final String KEY_DISTRIBUTOR = "distributor";

    private UnifiedPush() {}

    static SharedPreferences prefs(Context ctx) {
        return ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
    }

    /** Installed distributors (package names), excluding Accord itself. */
    public static List<String> distributors(Context ctx) {
        List<String> out = new ArrayList<>();
        PackageManager pm = ctx.getPackageManager();
        List<ResolveInfo> found = pm.queryBroadcastReceivers(new Intent(ACTION_REGISTER), PackageManager.GET_RESOLVED_FILTER);
        for (ResolveInfo ri : found) {
            if (ri.activityInfo == null) continue;
            String pkg = ri.activityInfo.packageName;
            if (!pkg.equals(ctx.getPackageName()) && !out.contains(pkg)) out.add(pkg);
        }
        return out;
    }

    /** The saved distributor if it is still installed, else the first installed one. */
    public static String distributor(Context ctx) {
        List<String> all = distributors(ctx);
        String saved = prefs(ctx).getString(KEY_DISTRIBUTOR, null);
        if (saved != null && all.contains(saved)) return saved;
        if (all.isEmpty()) return null;
        prefs(ctx).edit().putString(KEY_DISTRIBUTOR, all.get(0)).apply();
        return all.get(0);
    }

    /** Human-readable push status for Settings ("ntfy", or why there is no push). */
    public static String status(Context ctx) {
        String d = distributor(ctx);
        if (d == null) return "";
        try {
            PackageManager pm = ctx.getPackageManager();
            return pm.getApplicationLabel(pm.getApplicationInfo(d, 0)).toString();
        } catch (PackageManager.NameNotFoundException e) {
            return d;
        }
    }

    /** Ask the distributor for an endpoint for `token`; false when none is installed. */
    public static boolean register(Context ctx, String token, String description) {
        String d = distributor(ctx);
        if (d == null) return false;
        Intent i = new Intent(ACTION_REGISTER);
        i.setPackage(d);
        i.putExtra("token", token);
        i.putExtra("application", ctx.getPackageName());
        i.putExtra("message", description);
        i.putExtra("features", new String[] {"org.unifiedpush.android.distributor.feature.BYTES_MESSAGE"});
        // AND_3: proves to the distributor which app is registering.
        Intent dummy = new Intent("org.unifiedpush.dummy");
        dummy.setPackage(ctx.getPackageName());
        i.putExtra("pi", PendingIntent.getBroadcast(ctx, 0, dummy, PendingIntent.FLAG_IMMUTABLE));
        ctx.sendBroadcast(i);
        return true;
    }

    /** Drop `token`'s endpoint (an account was removed). */
    public static void unregister(Context ctx, String token) {
        String d = distributor(ctx);
        prefs(ctx).edit().remove("endpoint." + token).apply();
        if (d == null) return;
        Intent i = new Intent(ACTION_UNREGISTER);
        i.setPackage(d);
        i.putExtra("token", token);
        ctx.sendBroadcast(i);
    }

    /** The last endpoint the distributor gave `token`, or "" (Rust reads it at start). */
    public static String endpoint(Context ctx, String token) {
        return prefs(ctx).getString("endpoint." + token, "");
    }

    static void saveEndpoint(Context ctx, String token, String endpoint) {
        prefs(ctx).edit().putString("endpoint." + token, endpoint).apply();
    }

    static void acknowledge(Context ctx, String token, String id) {
        String d = distributor(ctx);
        if (d == null || id == null) return;
        Intent i = new Intent(ACTION_MESSAGE_ACK);
        i.setPackage(d);
        i.putExtra("token", token);
        i.putExtra("id", id);
        ctx.sendBroadcast(i);
    }
}
