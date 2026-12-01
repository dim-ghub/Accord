package dev.accord;

import android.app.Activity;
import android.content.ClipData;
import android.content.ContentValues;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.ext.SdkExtensions;
import android.provider.MediaStore;
import android.util.Log;

import org.json.JSONArray;

import java.io.File;
import java.util.ArrayList;

/**
 * Takes a photo or video with the camera app, or picks several photos and videos, then hands
 * copies (in the app's cache) to Rust for the pre-send preview. Framework APIs only: the
 * camera writes into a MediaStore entry we create (no FileProvider), removed after copying.
 */
public class MediaPickerActivity extends Activity {
    private static final String TAG = "AccordMedia";
    private static final int REQUEST = 1;
    private Uri mCaptureUri;

    /** The chosen files' paths as a JSON array; false when nobody is listening. */
    static native boolean nativeOnMedia(String json);

    /** Start a pick: mode is "photo", "video" or "gallery". */
    public static void start(Activity from, String mode) {
        Intent i = new Intent(from, MediaPickerActivity.class);
        i.putExtra("mode", mode);
        from.startActivity(i);
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        if (saved != null) {
            String capture = saved.getString("capture");
            mCaptureUri = capture == null ? null : Uri.parse(capture);
            return;
        }
        String mode = getIntent().getStringExtra("mode");
        try {
            Intent i;
            if (("photo".equals(mode) || "video".equals(mode)) && !QrScanner.ensurePermission(this)) {
                // Declaring CAMERA (for the QR scanner) means camera intents need it granted too.
                finish();
                return;
            }
            if ("photo".equals(mode) || "video".equals(mode)) {
                boolean video = "video".equals(mode);
                ContentValues v = new ContentValues();
                v.put(MediaStore.MediaColumns.DISPLAY_NAME, "accord-" + System.currentTimeMillis() + (video ? ".mp4" : ".jpg"));
                v.put(MediaStore.MediaColumns.MIME_TYPE, video ? "video/mp4" : "image/jpeg");
                mCaptureUri = getContentResolver().insert(
                        video ? MediaStore.Video.Media.EXTERNAL_CONTENT_URI : MediaStore.Images.Media.EXTERNAL_CONTENT_URI, v);
                i = new Intent(video ? MediaStore.ACTION_VIDEO_CAPTURE : MediaStore.ACTION_IMAGE_CAPTURE);
                i.putExtra(MediaStore.EXTRA_OUTPUT, mCaptureUri);
                i.addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            } else if (photoPickerAvailable()) {
                i = new Intent(MediaStore.ACTION_PICK_IMAGES);
                // The picker allows up to 100; 20 keeps a single send reasonable.
                i.putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, 20);
            } else {
                i = new Intent(Intent.ACTION_GET_CONTENT);
                i.setType("*/*");
                i.putExtra(Intent.EXTRA_MIME_TYPES, new String[] {"image/*", "video/*"});
                i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                i.addCategory(Intent.CATEGORY_OPENABLE);
            }
            startActivityForResult(i, REQUEST);
        } catch (Exception e) {
            Log.w(TAG, "couldn't start the picker", e);
            cleanup();
            finish();
        }
    }

    /** The system Photo Picker: Android 13+, or 11–12 with the Play system update. */
    private static boolean photoPickerAvailable() {
        if (Build.VERSION.SDK_INT >= 33) return true;
        return SdkExtensions.getExtensionVersion(Build.VERSION_CODES.R) >= 2;
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        if (mCaptureUri != null) out.putString("capture", mCaptureUri.toString());
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        final ArrayList<Uri> uris = new ArrayList<>();
        final Uri capture = mCaptureUri;
        if (result == RESULT_OK) {
            if (capture != null) {
                uris.add(capture);
            } else if (data != null) {
                ClipData clip = data.getClipData();
                if (clip != null) {
                    for (int k = 0; k < clip.getItemCount(); k++) uris.add(clip.getItemAt(k).getUri());
                } else if (data.getData() != null) {
                    uris.add(data.getData());
                }
            }
        }
        final android.content.Context app = getApplicationContext();
        if (!uris.isEmpty()) {
            new Thread(() -> {
                File dir = new File(app.getCacheDir(), "outgoing");
                if (!dir.isDirectory() && !dir.mkdirs()) Log.w(TAG, "couldn't create " + dir);
                JSONArray paths = new JSONArray();
                for (Uri u : uris) {
                    File f = ShareBridge.copy(app, u, dir);
                    if (f != null) paths.put(f.getAbsolutePath());
                }
                if (capture != null) app.getContentResolver().delete(capture, null, null);
                try {
                    nativeOnMedia(paths.toString());
                } catch (UnsatisfiedLinkError e) {
                    Log.w(TAG, "native side not loaded");
                }
            }, "accord-media").start();
        } else {
            cleanup();
        }
        finish();
    }

    private void cleanup() {
        if (mCaptureUri != null) {
            try {
                getContentResolver().delete(mCaptureUri, null, null);
            } catch (Exception ignored) {
            }
            mCaptureUri = null;
        }
    }
}
