// SPDX-License-Identifier: AGPL-3.0-or-later
package im.anemo.app;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

/**
 * Finds out where the device is, once, when the user shares their location.
 * Everything here runs on the main thread, and each {@link #find} is
 * answered by one {@link #located}.
 */
public final class Whereabouts {
    static final int PERMISSION_REQUEST = 8;

    /** Good enough to stop looking, in metres. */
    private static final float PRECISE = 30;
    /** How long to look for something better, in milliseconds. */
    private static final long PATIENCE = 20_000;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static Search search;

    private Whereabouts() {}

    /** Called from Rust on any thread. Asks for the permission first. */
    public static void find() {
        MAIN.post(() -> {
            AnemoActivity activity = AnemoActivity.current();
            if (activity == null) {
                failed("The app is not ready. Try again.");
            } else if (allowed(activity)) {
                start(activity);
            } else {
                activity.requestPermissions(new String[] {
                    Manifest.permission.ACCESS_FINE_LOCATION,
                    Manifest.permission.ACCESS_COARSE_LOCATION,
                }, PERMISSION_REQUEST);
            }
        });
    }

    /** The user answered whether Anemo may know. */
    static void answered(AnemoActivity activity) {
        if (allowed(activity)) start(activity);
        else failed("Anemo is not allowed to see where this device is. "
                + "You can allow that in Android's settings for the app.");
    }

    private static boolean allowed(Context context) {
        // On Android 12 and later the user may allow only roughly where.
        return context.checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION)
                        == PackageManager.PERMISSION_GRANTED
                || context.checkSelfPermission(Manifest.permission.ACCESS_COARSE_LOCATION)
                        == PackageManager.PERMISSION_GRANTED;
    }

    private static void start(Context context) {
        if (search != null) search.stop();
        search = new Search(context.getSystemService(LocationManager.class));
        search.start();
    }

    private static void failed(String problem) {
        located(0, 0, 0, problem);
    }

    /** Listens to every way the device has to tell, and keeps the best. */
    private static final class Search implements LocationListener {
        private final LocationManager manager;
        private final Runnable enough = this::finish;
        private Location best;

        Search(LocationManager manager) {
            this.manager = manager;
        }

        void start() {
            boolean any = false;
            for (String provider : manager.getProviders(true)) {
                if (provider.equals(LocationManager.PASSIVE_PROVIDER)) continue;
                try {
                    manager.requestLocationUpdates(provider, 0, 0, this, Looper.getMainLooper());
                    any = true;
                } catch (SecurityException | IllegalArgumentException e) {
                    // GPS alone tells exactly where, which may not be allowed.
                    Log.i("anemo", "no location from " + provider + ": " + e.getMessage());
                }
            }
            if (any) {
                MAIN.postDelayed(enough, PATIENCE);
            } else {
                stop();
                failed("Location is turned off on this device.");
            }
        }

        void stop() {
            MAIN.removeCallbacks(enough);
            manager.removeUpdates(this);
            if (search == this) search = null;
        }

        private void finish() {
            stop();
            if (best == null) {
                failed("The device could not find out where it is.");
            } else {
                located(best.getLatitude(), best.getLongitude(),
                        best.hasAccuracy() ? best.getAccuracy() : -1, null);
            }
        }

        @Override public void onLocationChanged(Location found) {
            if (best == null || found.getAccuracy() < best.getAccuracy()) best = found;
            if (best.hasAccuracy() && best.getAccuracy() <= PRECISE) finish();
        }

        // Without defaults before Android 11.
        @Override public void onProviderEnabled(String provider) {}

        @Override public void onProviderDisabled(String provider) {}

        @SuppressWarnings("deprecation")
        @Override public void onStatusChanged(String provider, int status, Bundle extras) {}
    }

    /** Where the device is; or, with a problem, what to tell the user. */
    private static native void located(
            double latitude, double longitude, double accuracy, String problem);
}
