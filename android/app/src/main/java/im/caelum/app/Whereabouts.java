// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;

/**
 * Finds out where the device is, when the user shares their location: once,
 * or as it moves, which {@link ConnectionService} keeps going while the app is
 * in the background. Everything here runs on the main thread. Each
 * {@link #find} is answered by one {@link #located}, and a {@link #follow} by
 * many, until {@link #unfollow} or a problem.
 */
public final class Whereabouts {
    static final int PERMISSION_REQUEST = 8;
    static final int CLOSED_REQUEST = 10;

    /** Good enough to stop looking, in metres. */
    private static final float PRECISE = 30;
    /** How long to look for something better, in milliseconds. */
    private static final long PATIENCE = 20_000;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static Search search;

    /** How often to look while following, in milliseconds. */
    private static final long PACE = 10_000;
    /** After this long without a better one, a worse place will do. */
    private static final long STALE = 30_000;

    /** What the user is being asked to allow. */
    private static boolean findAsked;
    /** The app wants to follow the device. */
    private static boolean following;
    private static Trail trail;

    /** An answer that comes sooner is not the user's, in milliseconds. */
    private static final long UNASKED = 400;

    private static final String TURNED_OFF = "Location is turned off on this device.";

    private Whereabouts() {}

    /** Called from Rust on any thread. Asks for the permission first. */
    public static void find() {
        MAIN.post(() -> {
            MainActivity activity = MainActivity.current();
            if (activity == null) {
                failed("The app is not ready. Try again.");
            } else if (allowed(activity)) {
                start(activity);
            } else {
                findAsked = true;
                ask(activity);
            }
        });
    }

    /** Called from Rust on any thread. Asks for the permission first. */
    public static void follow() {
        MAIN.post(() -> {
            following = true;
            Context context = MainActivity.appContext();
            MainActivity activity = MainActivity.current();
            if (context != null && allowed(context)) {
                startTrail(context);
            } else if (activity == null) {
                lost("The app is not ready. Try again.");
            } else {
                ask(activity);
            }
        });
    }

    /** Called from Rust on any thread. */
    public static void unfollow() {
        MAIN.post(Whereabouts::stopTrail);
    }

    /**
     * Whether Android tells where the device is while the app is closed too:
     * the user has to allow that all the time.
     */
    static boolean alsoClosed(Context context) {
        if (!allowed(context)) return false;
        return Build.VERSION.SDK_INT < Build.VERSION_CODES.Q
                || context.checkSelfPermission(Manifest.permission.ACCESS_BACKGROUND_LOCATION)
                        == PackageManager.PERMISSION_GRANTED;
    }

    /** When the user was asked to allow it all the time, in milliseconds. */
    private static long closedAsked;

    /**
     * Asks the user to allow it all the time, which Android 11 and later do
     * in their settings for the app. Called from Rust on any thread.
     */
    public static void askAlsoClosed() {
        MAIN.post(() -> {
            MainActivity activity = MainActivity.current();
            if (activity == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return;
            closedAsked = SystemClock.elapsedRealtime();
            activity.requestPermissions(
                    new String[] {Manifest.permission.ACCESS_BACKGROUND_LOCATION},
                    CLOSED_REQUEST);
        });
    }

    /** The user answered that, or Android did not ask again. */
    static void closedAnswered(MainActivity activity) {
        if (alsoClosed(activity)) {
            ConnectionService.sharesChanged(activity.getApplicationContext());
            StayConnected.askUnrestricted();
        } else if (SystemClock.elapsedRealtime() - closedAsked < UNASKED) {
            activity.openAppSettings();
        }
    }

    private static void ask(MainActivity activity) {
        activity.requestPermissions(new String[] {
            Manifest.permission.ACCESS_FINE_LOCATION,
            Manifest.permission.ACCESS_COARSE_LOCATION,
        }, PERMISSION_REQUEST);
    }

    private static void startTrail(Context context) {
        if (trail != null) return;
        // First the service, without which Android tells nothing once the
        // app is in the background.
        ConnectionService.setFollowing(context, true);
        trail = new Trail(context.getSystemService(LocationManager.class));
        if (!trail.start()) lost(TURNED_OFF);
    }

    private static void stopTrail() {
        following = false;
        if (trail == null) return;
        trail.stop();
        trail = null;
        Context context = MainActivity.appContext();
        if (context != null) ConnectionService.setFollowing(context, false);
    }

    /** Ends following, and says why. */
    private static void lost(String problem) {
        stopTrail();
        located(true, 0, 0, 0, problem);
    }

    /** The user answered whether Caelum may know. */
    static void answered(MainActivity activity) {
        boolean allowed = allowed(activity);
        String refused = BuildConfig.NAME + " is not allowed to see where this device is. "
                + "You can allow that in Android's settings for the app.";
        if (findAsked) {
            findAsked = false;
            if (allowed) start(activity);
            else failed(refused);
        }
        if (following) {
            if (allowed) startTrail(activity.getApplicationContext());
            else lost(refused);
        }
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
        located(false, 0, 0, 0, problem);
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
                    Log.i(BuildConfig.FLAVOR, "no location from " + provider + ": " + e.getMessage());
                }
            }
            if (any) {
                MAIN.postDelayed(enough, PATIENCE);
            } else {
                stop();
                failed(TURNED_OFF);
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
                tell(false, best);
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

    /** Follows the device, by the most exact way that keeps telling. */
    private static final class Trail implements LocationListener {
        private final LocationManager manager;
        private Location last;

        Trail(LocationManager manager) {
            this.manager = manager;
        }

        /** Says whether anything tells where the device is. */
        boolean start() {
            boolean any = false;
            for (String provider : manager.getAllProviders()) {
                if (provider.equals(LocationManager.PASSIVE_PROVIDER)) continue;
                try {
                    // One that is turned off tells once it is turned on.
                    manager.requestLocationUpdates(
                            provider, PACE, 0, this, Looper.getMainLooper());
                    any |= manager.isProviderEnabled(provider);
                } catch (SecurityException | IllegalArgumentException e) {
                    Log.i(BuildConfig.FLAVOR, "no location from " + provider + ": " + e.getMessage());
                }
            }
            return any;
        }

        void stop() {
            manager.removeUpdates(this);
        }

        @Override public void onLocationChanged(Location found) {
            boolean worse = last != null
                    && found.getAccuracy() > last.getAccuracy()
                    && !found.getProvider().equals(last.getProvider())
                    && found.getElapsedRealtimeNanos() - last.getElapsedRealtimeNanos()
                            < STALE * 1_000_000;
            if (worse) return;
            last = found;
            tell(true, found);
        }

        // Without defaults before Android 11.
        @Override public void onProviderEnabled(String provider) {}

        @Override public void onProviderDisabled(String provider) {}

        @SuppressWarnings("deprecation")
        @Override public void onStatusChanged(String provider, int status, Bundle extras) {}
    }

    private static void tell(boolean following, Location here) {
        located(following, here.getLatitude(), here.getLongitude(),
                here.hasAccuracy() ? here.getAccuracy() : -1, null);
    }

    /**
     * Where the device is; or, with a problem, what to tell the user. Goes to
     * who follows the device, or to who asked once.
     */
    private static native void located(boolean following,
            double latitude, double longitude, double accuracy, String problem);
}
