package dev.accord;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationManager;

/** Best-effort last known location via Android's framework LocationManager (no Play Services). */
public final class LocationHelper {
    private LocationHelper() {}

    /** Returns "lat,lon" or "" if permission isn't granted or no fix is cached yet. */
    public static String getLastLocation(Context ctx) {
        boolean fine = ctx.checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION)
                == PackageManager.PERMISSION_GRANTED;
        boolean coarse = ctx.checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION)
                == PackageManager.PERMISSION_GRANTED;
        if (!fine && !coarse) return "";

        LocationManager lm = ctx.getSystemService(LocationManager.class);
        if (lm == null) return "";

        Location best = null;
        String[] providers = new String[] {
                LocationManager.GPS_PROVIDER,
                LocationManager.NETWORK_PROVIDER,
                LocationManager.PASSIVE_PROVIDER,
        };
        for (String p : providers) {
            try {
                Location loc = lm.getLastKnownLocation(p);
                if (loc != null && (best == null || loc.getTime() > best.getTime())) {
                    best = loc;
                }
            } catch (SecurityException | IllegalArgumentException ignored) {
            }
        }
        if (best == null) return "";
        return best.getLatitude() + "," + best.getLongitude();
    }
}
