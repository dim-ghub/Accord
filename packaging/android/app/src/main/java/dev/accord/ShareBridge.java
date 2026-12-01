package dev.accord;

import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;

/**
 * Android share sheet → Accord: ACTION_SEND / ACTION_SEND_MULTIPLE text and files are copied
 * into the app's cache (the backend can't read content:// URIs) and handed to Rust, which
 * asks which conversation to send them to.
 */
public final class ShareBridge {
    private static final String TAG = "AccordShare";
    private static final ArrayList<String> sPending = new ArrayList<>();

    private ShareBridge() {}

    /** Hand a share to the UI; false when it isn't listening yet. */
    static native boolean nativeOnShare(String json);

    /** Whether `intent` is a share to Accord; if so, handle it in the background. */
    public static boolean handle(Context ctx, Intent intent) {
        if (intent == null) return false;
        String action = intent.getAction();
        if (!Intent.ACTION_SEND.equals(action) && !Intent.ACTION_SEND_MULTIPLE.equals(action)) return false;
        final Context app = ctx.getApplicationContext();
        final Intent copy = new Intent(intent);
        // Consume it so a configuration change doesn't share twice.
        intent.setAction(Intent.ACTION_MAIN);
        new Thread(() -> deliver(build(app, copy)), "accord-share").start();
        return true;
    }

    private static String build(Context ctx, Intent intent) {
        JSONObject out = new JSONObject();
        try {
            CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
            String subject = intent.getStringExtra(Intent.EXTRA_SUBJECT);
            if (text != null) {
                String t = text.toString();
                if (subject != null && !subject.isEmpty() && !t.contains(subject)) t = subject + "\n" + t;
                out.put("text", t);
            }
            ArrayList<Uri> uris = new ArrayList<>();
            if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
                ArrayList<Uri> list = streams(intent);
                if (list != null) uris.addAll(list);
            } else {
                Uri u = stream(intent);
                if (u != null) uris.add(u);
            }
            JSONArray paths = new JSONArray();
            File dir = new File(ctx.getCacheDir(), "shared");
            if (!dir.isDirectory() && !dir.mkdirs()) Log.w(TAG, "couldn't create " + dir);
            for (Uri u : uris) {
                File f = copy(ctx, u, dir);
                if (f != null) paths.put(f.getAbsolutePath());
            }
            out.put("paths", paths);
        } catch (JSONException e) {
            Log.w(TAG, "share", e);
        }
        return out.toString();
    }

    // The typed getters are API 33+; minSdk is 31.
    @SuppressWarnings("deprecation")
    private static Uri stream(Intent intent) {
        if (android.os.Build.VERSION.SDK_INT >= 33) return intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri.class);
        return intent.getParcelableExtra(Intent.EXTRA_STREAM);
    }

    @SuppressWarnings("deprecation")
    private static ArrayList<Uri> streams(Intent intent) {
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            return intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri.class);
        }
        return intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
    }

    private static String displayName(ContentResolver cr, Uri uri) {
        try (Cursor c = cr.query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                String name = c.getString(0);
                if (name != null && !name.isEmpty()) return name.replace('/', '_');
            }
        } catch (Exception ignored) {
        }
        String last = uri.getLastPathSegment();
        return last == null ? "shared" : last.replace('/', '_');
    }

    private static File copy(Context ctx, Uri uri, File dir) {
        ContentResolver cr = ctx.getContentResolver();
        String name = displayName(cr, uri);
        File out = new File(dir, System.currentTimeMillis() + "-" + name);
        try (InputStream in = cr.openInputStream(uri); OutputStream os = new FileOutputStream(out)) {
            if (in == null) return null;
            byte[] buf = new byte[64 * 1024];
            int n;
            while ((n = in.read(buf)) > 0) os.write(buf, 0, n);
            return out;
        } catch (Exception e) {
            Log.w(TAG, "couldn't copy " + uri, e);
            return null;
        }
    }

    private static void deliver(String json) {
        boolean handled = false;
        try {
            handled = nativeOnShare(json);
        } catch (UnsatisfiedLinkError ignored) {
        }
        if (!handled) {
            synchronized (sPending) {
                sPending.add(json);
            }
        }
    }

    /** Shares that arrived before the UI was ready, one JSON object per line. */
    public static String drainPending() {
        synchronized (sPending) {
            String out = String.join("\n", sPending);
            sPending.clear();
            return out;
        }
    }
}
