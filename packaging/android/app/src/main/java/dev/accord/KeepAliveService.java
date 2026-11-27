package dev.accord;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * Keeps Accord running while it is in the background for something that can't wait, such as
 * verifying this device from another app: Android freezes background apps within seconds,
 * which would stall the exchange until the other side gives up. A quiet notification shows
 * while it runs. Started and stopped from Rust (accord-app's os::keep_alive).
 */
public class KeepAliveService extends Service {
    private static final String CHANNEL = "accord_keep_alive";
    private static final int ID = 1;

    public static void start(Context ctx) {
        ctx.startForegroundService(new Intent(ctx, KeepAliveService.class));
    }

    public static void stop(Context ctx) {
        ctx.stopService(new Intent(ctx, KeepAliveService.class));
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm.getNotificationChannel(CHANNEL) == null) {
            NotificationChannel ch =
                    new NotificationChannel(CHANNEL, "Staying connected", NotificationManager.IMPORTANCE_MIN);
            ch.setDescription("Shown while Accord finishes something in the background, such as verification");
            nm.createNotificationChannel(ch);
        }
        Intent open = new Intent();
        open.setClassName(this, "dev.gpui.mobile.GpuiActivity");
        open.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent tap = PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE);
        Notification n = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle("Accord")
                .setContentText("Verifying this device")
                .setContentIntent(tap)
                .setOngoing(true)
                .build();
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(ID, n);
        }
        // If the system kills the process, there's nothing to resume: don't restart.
        return START_NOT_STICKY;
    }

    @Override
    public void onTimeout(int startId, int fgsType) {
        // Android 15 limits data-sync services; give up quietly.
        stopSelf();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
