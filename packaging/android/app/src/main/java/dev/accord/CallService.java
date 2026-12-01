package dev.accord;

import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.IBinder;

/** Keeps the microphone (and the call) alive while an in-app call runs in the background. */
public class CallService extends Service {
    private static final int ID = 2;

    public static void start(Context ctx) {
        ctx.startForegroundService(new Intent(ctx, CallService.class));
    }

    public static void stop(Context ctx) {
        ctx.stopService(new Intent(ctx, CallService.class));
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        AndroidNotifier.ensureChannels(this);
        Intent open = new Intent(this, CallActivity.class);
        open.addFlags(Intent.FLAG_ACTIVITY_REORDER_TO_FRONT | Intent.FLAG_ACTIVITY_NEW_TASK);
        PendingIntent tap = PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE);
        Notification n = new Notification.Builder(this, AndroidNotifier.CH_BACKGROUND)
                .setSmallIcon(android.R.drawable.stat_sys_phone_call)
                .setContentTitle("Accord")
                .setContentText("In a call")
                .setCategory(Notification.CATEGORY_CALL)
                .setContentIntent(tap)
                .setOngoing(true)
                .build();
        try {
            startForeground(ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
        } catch (Exception e) {
            // Microphone permission not granted yet: run without the foreground type.
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
