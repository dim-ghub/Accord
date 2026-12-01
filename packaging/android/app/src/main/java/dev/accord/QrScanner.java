package dev.accord;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;

import java.nio.ByteBuffer;
import java.util.Collections;
import java.util.concurrent.Executor;

/**
 * The back camera's greyscale frames for Accord's QR scanner (framework Camera2 only). Rust
 * polls {@link #frame}, shows it as the viewfinder and decodes QR codes from it.
 */
public final class QrScanner {
    private static final String TAG = "AccordQr";
    private static final int W = 1280, H = 720;

    private static HandlerThread sThread;
    private static Handler sHandler;
    private static CameraDevice sCamera;
    private static CameraCaptureSession sSession;
    private static ImageReader sReader;
    private static volatile byte[] sFrame;
    private static volatile int sWidth, sHeight, sRotation;
    private static volatile long sFrameNo;
    private static volatile String sError;

    private QrScanner() {}

    /** Whether the camera permission is granted; asks for it when not. */
    public static boolean ensurePermission(Activity activity) {
        if (activity.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) return true;
        activity.runOnUiThread(() -> activity.requestPermissions(new String[] {Manifest.permission.CAMERA}, 4712));
        return false;
    }

    /** Start the back camera; false when there is none or permission is missing. */
    public static synchronized boolean start(Activity activity) {
        if (sCamera != null) return true;
        if (!ensurePermission(activity)) return false;
        Context ctx = activity.getApplicationContext();
        CameraManager cm = ctx.getSystemService(CameraManager.class);
        if (cm == null) return false;
        try {
            String id = null;
            for (String c : cm.getCameraIdList()) {
                Integer facing = cm.getCameraCharacteristics(c).get(CameraCharacteristics.LENS_FACING);
                if (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK) {
                    id = c;
                    break;
                }
            }
            if (id == null && cm.getCameraIdList().length > 0) id = cm.getCameraIdList()[0];
            if (id == null) return false;
            Integer orientation = cm.getCameraCharacteristics(id).get(CameraCharacteristics.SENSOR_ORIENTATION);
            sRotation = orientation == null ? 0 : orientation;
            sThread = new HandlerThread("accord-qr");
            sThread.start();
            sHandler = new Handler(sThread.getLooper());
            sError = null;
            sFrameNo = 0;
            sReader = ImageReader.newInstance(W, H, ImageFormat.YUV_420_888, 2);
            sReader.setOnImageAvailableListener(QrScanner::onImage, sHandler);
            cm.openCamera(id, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice camera) {
                    synchronized (QrScanner.class) {
                        sCamera = camera;
                    }
                    startSession(camera);
                }

                @Override
                public void onDisconnected(CameraDevice camera) {
                    camera.close();
                }

                @Override
                public void onError(CameraDevice camera, int error) {
                    sError = "The camera isn't available (" + error + ")";
                    camera.close();
                }
            }, sHandler);
            return true;
        } catch (CameraAccessException | SecurityException e) {
            Log.w(TAG, "camera", e);
            sError = "The camera isn't available";
            return false;
        }
    }

    private static void startSession(CameraDevice camera) {
        try {
            Executor exec = sHandler::post;
            SessionConfiguration config = new SessionConfiguration(
                    SessionConfiguration.SESSION_REGULAR,
                    Collections.singletonList(new OutputConfiguration(sReader.getSurface())),
                    exec,
                    new CameraCaptureSession.StateCallback() {
                        @Override
                        public void onConfigured(CameraCaptureSession session) {
                            sSession = session;
                            try {
                                CaptureRequest.Builder b = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                                b.addTarget(sReader.getSurface());
                                b.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                                session.setRepeatingRequest(b.build(), null, sHandler);
                            } catch (CameraAccessException | IllegalStateException e) {
                                sError = "The camera stopped";
                            }
                        }

                        @Override
                        public void onConfigureFailed(CameraCaptureSession session) {
                            sError = "The camera couldn't start";
                        }
                    });
            camera.createCaptureSession(config);
        } catch (CameraAccessException e) {
            sError = "The camera couldn't start";
        }
    }

    private static void onImage(ImageReader r) {
        Image img = r.acquireLatestImage();
        if (img == null) return;
        try {
            int w = img.getWidth(), h = img.getHeight();
            Image.Plane y = img.getPlanes()[0];
            ByteBuffer b = y.getBuffer();
            int stride = y.getRowStride();
            byte[] out = new byte[w * h];
            for (int row = 0; row < h; row++) {
                b.position(row * stride);
                b.get(out, row * w, Math.min(w, b.remaining()));
            }
            sWidth = w;
            sHeight = h;
            sFrame = out;
            sFrameNo++;
        } catch (Exception e) {
            Log.w(TAG, "frame", e);
        } finally {
            img.close();
        }
    }

    public static long frameNo() {
        return sFrameNo;
    }

    /** {width, height, sensor rotation in degrees}. */
    public static int[] geometry() {
        return new int[] {sWidth, sHeight, sRotation};
    }

    /** The latest greyscale frame (width × height bytes), or null. */
    public static byte[] frame() {
        return sFrame;
    }

    public static String takeError() {
        String e = sError;
        sError = null;
        return e;
    }

    public static synchronized void stop() {
        try {
            if (sSession != null) sSession.close();
            if (sCamera != null) sCamera.close();
            if (sReader != null) sReader.close();
        } catch (Exception ignored) {
        }
        sSession = null;
        sCamera = null;
        sReader = null;
        sFrame = null;
        if (sThread != null) sThread.quitSafely();
        sThread = null;
    }
}
