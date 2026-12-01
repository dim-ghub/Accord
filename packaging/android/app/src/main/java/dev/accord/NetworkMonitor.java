package dev.accord;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;

/**
 * Tells Rust when the device goes offline or comes back (the offline banner, and waking the
 * send queues), and schedules {@link SendQueueJob} so messages queued offline go out once
 * there is a network again, even if Accord was closed in the meantime.
 */
public final class NetworkMonitor {
    private static boolean sStarted = false;

    private NetworkMonitor() {}

    static native void nativeOnNetwork(boolean online);

    private static void report(boolean online) {
        try {
            nativeOnNetwork(online);
        } catch (UnsatisfiedLinkError ignored) {
        }
    }

    private static boolean online(ConnectivityManager cm) {
        Network n = cm.getActiveNetwork();
        if (n == null) return false;
        NetworkCapabilities caps = cm.getNetworkCapabilities(n);
        return caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
    }

    public static synchronized void start(Context ctx) {
        if (sStarted) return;
        final Context app = ctx.getApplicationContext();
        ConnectivityManager cm = app.getSystemService(ConnectivityManager.class);
        if (cm == null) return;
        sStarted = true;
        report(online(cm));
        cm.registerDefaultNetworkCallback(new ConnectivityManager.NetworkCallback() {
            @Override
            public void onAvailable(Network network) {
                report(true);
            }

            @Override
            public void onLost(Network network) {
                report(false);
                SendQueueJob.schedule(app);
            }
        });
    }
}
