package dev.accord;

import android.graphics.Bitmap;
import android.graphics.ImageFormat;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaMetadataRetriever;
import android.media.MediaPlayer;
import android.os.Handler;
import android.os.HandlerThread;

import java.nio.ByteBuffer;
import java.util.HashMap;

/**
 * In-app video for Accord on Android using only framework APIs: MediaPlayer decodes and plays
 * the sound, its frames land in an ImageReader (YUV_420_888) and are packed as I420 for Rust,
 * which converts them to BGRA for GPUI (crates/accord-app/src/video_android.rs).
 */
public final class VideoPlayback {
    private static final HashMap<Long, Player> sPlayers = new HashMap<>();
    private static long sNextId = 1;
    private static HandlerThread sThread;

    private VideoPlayback() {}

    private static final class Player {
        MediaPlayer mp;
        ImageReader reader;
        int width, height, rotation;
        /** The decoder's frame size (may differ from the metadata's). */
        volatile int frameW, frameH;
        volatile byte[] frame;
        volatile long frameNo;
        volatile boolean ended;
        volatile String error;
    }

    private static synchronized Handler handler() {
        if (sThread == null) {
            sThread = new HandlerThread("accord-video");
            sThread.start();
        }
        return new Handler(sThread.getLooper());
    }

    private static synchronized Player get(long id) {
        return sPlayers.get(id);
    }

    /** Width, height and rotation (degrees) of a video file, or null. */
    private static int[] meta(String path) {
        MediaMetadataRetriever r = new MediaMetadataRetriever();
        try {
            r.setDataSource(path);
            int w = Integer.parseInt(r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH));
            int h = Integer.parseInt(r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT));
            String rot = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION);
            return new int[] {w, h, rot == null ? 0 : Integer.parseInt(rot)};
        } catch (Exception e) {
            return null;
        } finally {
            try {
                r.release();
            } catch (Exception ignored) {
            }
        }
    }

    /**
     * The first frame as RGBA, after an 8-byte header (width, height as big-endian ints),
     * already rotated upright. Null when it can't be decoded.
     */
    public static byte[] firstFrame(String path) {
        MediaMetadataRetriever r = new MediaMetadataRetriever();
        try {
            r.setDataSource(path);
            Bitmap b = r.getFrameAtTime(0, MediaMetadataRetriever.OPTION_CLOSEST_SYNC);
            if (b == null) return null;
            if (b.getConfig() != Bitmap.Config.ARGB_8888) b = b.copy(Bitmap.Config.ARGB_8888, false);
            int w = b.getWidth(), h = b.getHeight();
            ByteBuffer buf = ByteBuffer.allocate(8 + w * h * 4);
            buf.putInt(w).putInt(h);
            b.copyPixelsToBuffer(buf);
            return buf.array();
        } catch (Exception e) {
            return null;
        } finally {
            try {
                r.release();
            } catch (Exception ignored) {
            }
        }
    }

    /** Open a local video; returns a handle (0 on failure). Starts paused. */
    public static long open(String path) {
        int[] m = meta(path);
        if (m == null || m[0] <= 0 || m[1] <= 0) return 0;
        final Player p = new Player();
        p.width = m[0];
        p.height = m[1];
        p.rotation = m[2];
        try {
            p.reader = ImageReader.newInstance(p.width, p.height, ImageFormat.YUV_420_888, 3);
            p.reader.setOnImageAvailableListener(r -> {
                Image img = r.acquireLatestImage();
                if (img == null) return;
                try {
                    byte[] packed = packI420(img);
                    p.frameW = img.getWidth();
                    p.frameH = img.getHeight();
                    p.frame = packed;
                    p.frameNo++;
                } catch (Exception e) {
                    p.error = "Couldn't read the video's frames";
                } finally {
                    img.close();
                }
            }, handler());
            p.mp = new MediaPlayer();
            p.mp.setDataSource(path);
            p.mp.setSurface(p.reader.getSurface());
            p.mp.setOnCompletionListener(mp -> p.ended = true);
            p.mp.setOnErrorListener((mp, what, extra) -> {
                p.error = "Playback failed (" + what + ")";
                return true;
            });
            p.mp.prepare();
        } catch (Exception e) {
            if (p.mp != null) p.mp.release();
            if (p.reader != null) p.reader.close();
            return 0;
        }
        synchronized (VideoPlayback.class) {
            long id = sNextId++;
            sPlayers.put(id, p);
            return id;
        }
    }

    /** Copy an image's Y, U and V planes into one I420 buffer (no row or pixel padding). */
    private static byte[] packI420(Image img) {
        int w = img.getWidth(), h = img.getHeight();
        int cw = (w + 1) / 2, ch = (h + 1) / 2;
        byte[] out = new byte[w * h + 2 * cw * ch];
        Image.Plane[] planes = img.getPlanes();
        int off = 0;
        for (int i = 0; i < 3; i++) {
            int pw = i == 0 ? w : cw, ph = i == 0 ? h : ch;
            ByteBuffer b = planes[i].getBuffer();
            int rowStride = planes[i].getRowStride(), pixelStride = planes[i].getPixelStride();
            byte[] row = new byte[rowStride];
            for (int y = 0; y < ph; y++) {
                int start = y * rowStride;
                int len = Math.min(rowStride, b.capacity() - start);
                if (len <= 0) break;
                b.position(start);
                b.get(row, 0, len);
                if (pixelStride == 1) {
                    System.arraycopy(row, 0, out, off + y * pw, Math.min(pw, len));
                } else {
                    for (int x = 0; x < pw && x * pixelStride < len; x++) out[off + y * pw + x] = row[x * pixelStride];
                }
            }
            off += pw * ph;
        }
        return out;
    }

    public static void play(long id) {
        Player p = get(id);
        if (p == null) return;
        if (p.ended) {
            p.mp.seekTo(0);
            p.ended = false;
        }
        p.mp.start();
    }

    public static void pause(long id) {
        Player p = get(id);
        if (p != null && p.mp.isPlaying()) p.mp.pause();
    }

    public static boolean isPlaying(long id) {
        Player p = get(id);
        return p != null && p.mp.isPlaying();
    }

    public static int positionMs(long id) {
        Player p = get(id);
        return p == null ? 0 : p.mp.getCurrentPosition();
    }

    public static int durationMs(long id) {
        Player p = get(id);
        return p == null ? 0 : Math.max(0, p.mp.getDuration());
    }

    public static void seek(long id, float fraction) {
        Player p = get(id);
        if (p == null) return;
        int to = (int) (Math.max(0f, Math.min(1f, fraction)) * p.mp.getDuration());
        p.mp.seekTo(to, MediaPlayer.SEEK_CLOSEST);
        p.ended = false;
    }

    /** An error to show once, or null. */
    public static String takeError(long id) {
        Player p = get(id);
        if (p == null) return null;
        String e = p.error;
        p.error = null;
        return e;
    }

    public static long frameNo(long id) {
        Player p = get(id);
        return p == null ? 0 : p.frameNo;
    }

    /** {width, height, rotation} of the frames. */
    public static int[] geometry(long id) {
        Player p = get(id);
        if (p == null) return new int[] {0, 0, 0};
        return new int[] {p.frameW > 0 ? p.frameW : p.width, p.frameH > 0 ? p.frameH : p.height, p.rotation};
    }

    /** The latest frame (I420), or null. */
    public static byte[] frame(long id) {
        Player p = get(id);
        return p == null ? null : p.frame;
    }

    public static void close(long id) {
        Player p;
        synchronized (VideoPlayback.class) {
            p = sPlayers.remove(id);
        }
        if (p == null) return;
        try {
            p.mp.release();
        } catch (Exception ignored) {
        }
        p.reader.close();
    }
}
