package dev.accord;

import android.Manifest;
import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.PictureInPictureParams;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.util.Rational;
import android.webkit.JavascriptInterface;
import android.webkit.PermissionRequest;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.util.HashMap;

/**
 * An in-app Element Call: a full-screen WebView in widget mode. Its widget API messages go
 * to Rust (matrix-sdk's widget driver, with this account's session) and replies come back,
 * so the call uses the person's own Matrix identity. Shrinks to picture-in-picture when the
 * person leaves the app; closes when the call hangs up.
 */
public class CallActivity extends Activity {
    private static final HashMap<Long, CallActivity> sOpen = new HashMap<>();
    private static final int PERMISSIONS = 4713;

    private WebView mWebView;
    private long mId;
    private boolean mCall;
    private PermissionRequest mPending;

    /** A widget API message from Element Call. */
    static native void nativeFromWidget(long id, String json);
    /** The call screen closed: stop the widget driver. */
    static native void nativeCallEnded(long id);

    /** Open session `id`, loading `url`: a call (foreground service, Telecom, picture-in-picture) or
     *  another room widget. */
    public static void start(Activity from, long id, String url, String title, boolean call) {
        Intent i = new Intent(from, CallActivity.class);
        i.putExtra("id", id);
        i.putExtra("url", url);
        i.putExtra("title", title);
        i.putExtra("call", call);
        if (!call) i.addFlags(Intent.FLAG_ACTIVITY_NEW_DOCUMENT | Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
        from.startActivity(i);
    }

    /** Close the call screen when disconnected externally (e.g. Bluetooth / Android Telecom). */
    public static void closeSession(long id) {
        CallActivity a;
        synchronized (sOpen) {
            a = sOpen.get(id);
        }
        if (a != null) {
            a.runOnUiThread(a::finish);
        }
    }

    /** A message from the widget driver to Element Call (called from Rust, any thread). */
    public static void toWidget(long id, String json) {
        CallActivity a;
        synchronized (sOpen) {
            a = sOpen.get(id);
        }
        if (a == null) return;
        a.runOnUiThread(() -> {
            if (a.mWebView != null) a.mWebView.evaluateJavascript("window.postMessage(" + json + ", '*');", null);
        });
    }

    /** Forwards Element Call's postMessage traffic to Rust. */
    private final class Bridge {
        @JavascriptInterface
        public void postMessage(String json) {
            // Element Call says the call is over: close (Rust stops the driver).
            if (json.contains("\"im.vector.hangup\"") || json.contains("\"io.element.close\"")) {
                runOnUiThread(CallActivity.this::finish);
            }
            try {
                nativeFromWidget(mId, json);
            } catch (UnsatisfiedLinkError ignored) {
            }
        }
    }

    /** Only messages meant for the client: requests from the widget and its replies to us. */
    private static final String LISTENER =
            "window.addEventListener('message', function(e) {"
                    + " var d = e.data; if (!d || typeof d !== 'object') return;"
                    + " if ((d.api === 'fromWidget' && !d.response) || (d.api === 'toWidget' && d.response)) {"
                    + "  accordBridge.postMessage(JSON.stringify(d)); } });";

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        mId = getIntent().getLongExtra("id", 0);
        mCall = getIntent().getBooleanExtra("call", true);
        String url = getIntent().getStringExtra("url");
        String title = getIntent().getStringExtra("title");
        synchronized (sOpen) {
            sOpen.put(mId, this);
        }
        if (mCall) {
            CallService.start(this, title);
            AccordConnectionService.startCall(this, mId, title);
        }
        mWebView = new WebView(this);
        WebSettings s = mWebView.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setMediaPlaybackRequiresUserGesture(false);
        mWebView.addJavascriptInterface(new Bridge(), "accordBridge");
        mWebView.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageStarted(WebView view, String u, android.graphics.Bitmap favicon) {
                view.evaluateJavascript(LISTENER, null);
            }

            @Override
            public void onPageFinished(WebView view, String u) {
                view.evaluateJavascript(LISTENER, null);
            }
        });
        mWebView.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onPermissionRequest(PermissionRequest request) {
                runOnUiThread(() -> grantOrAsk(request));
            }
        });
        setContentView(mWebView);
        if (url != null) mWebView.loadUrl(url);
    }

    /** Give the page the microphone / camera once Android has granted them to Accord. */
    private void grantOrAsk(PermissionRequest request) {
        boolean mic = checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
        boolean cam = checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
        if (mic && cam) {
            request.grant(request.getResources());
            return;
        }
        mPending = request;
        requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO, Manifest.permission.CAMERA}, PERMISSIONS);
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code != PERMISSIONS || mPending == null) return;
        java.util.ArrayList<String> granted = new java.util.ArrayList<>();
        boolean mic = checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
        boolean cam = checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
        for (String r : mPending.getResources()) {
            if ((r.equals(PermissionRequest.RESOURCE_AUDIO_CAPTURE) && mic)
                    || (r.equals(PermissionRequest.RESOURCE_VIDEO_CAPTURE) && cam)) {
                granted.add(r);
            }
        }
        if (granted.isEmpty()) mPending.deny();
        else mPending.grant(granted.toArray(new String[0]));
        mPending = null;
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        if (!mCall) return;
        // Keep the call on screen while using other apps.
        enterPictureInPictureMode(new PictureInPictureParams.Builder().setAspectRatio(new Rational(9, 16)).build());
    }

    @Override
    protected void onDestroy() {
        synchronized (sOpen) {
            sOpen.remove(mId);
        }
        if (mWebView != null) {
            mWebView.destroy();
            mWebView = null;
        }
        if (mCall) {
            AccordConnectionService.endCall(mId);
            CallService.stop(this);
        }
        try {
            nativeCallEnded(mId);
        } catch (UnsatisfiedLinkError ignored) {
        }
        super.onDestroy();
    }
}
