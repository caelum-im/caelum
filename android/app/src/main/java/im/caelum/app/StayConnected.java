// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.annotation.SuppressLint;
import android.content.ActivityNotFoundException;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.os.PowerManager;
import android.provider.Settings;
import android.util.Log;

import org.unifiedpush.android.connector.UnifiedPush;

/**
 * Whether the accounts stay connected while the app is closed, for devices
 * without a UnifiedPush distributor to wake them: {@link ConnectionService}
 * then goes on after the app leaves the recent apps, and starts again with
 * the device, which this receiver hears of, and after an update of the app.
 * Accounts that push instead look once, when the device started, for what
 * came while it was off.
 */
public final class StayConnected extends BroadcastReceiver {
    private static final String PREFERENCES = "background";
    private static final String KEY_ON = "stay-connected";

    // What state() says; must match crates/caelum-android/src/lib.rs.
    private static final int ON = 1;
    private static final int DECIDED = 2;
    private static final int PUSH = 4;
    private static final int UNRESTRICTED = 8;
    private static final int FOLLOWS = 16;

    static boolean isOn(Context context) {
        return preferences(context).getBoolean(KEY_ON, false);
    }

    /**
     * Whether staying connected is on, whether the user decided about it,
     * whether a distributor can wake the app instead, whether Android lets
     * the app run in the background without limits, and whether it tells the
     * app where the device is then. Called from Rust.
     */
    public static int state() {
        Context context = MainActivity.appContext();
        if (context == null) return 0;
        int state = 0;
        if (isOn(context)) state |= ON;
        if (preferences(context).contains(KEY_ON)) state |= DECIDED;
        if (!UnifiedPush.getDistributors(context).isEmpty()) state |= PUSH;
        PowerManager power = context.getSystemService(PowerManager.class);
        if (power.isIgnoringBatteryOptimizations(context.getPackageName())) {
            state |= UNRESTRICTED;
        }
        if (Whereabouts.alsoClosed(context)) state |= FOLLOWS;
        return state;
    }

    /** Turns staying connected on or off. Called from Rust. */
    public static void set(boolean on) {
        Context context = MainActivity.appContext();
        if (context == null) return;
        // Written before returning: the app may be closed right after.
        preferences(context).edit().putBoolean(KEY_ON, on).commit();
        if (on) askUnrestricted();
    }

    /**
     * Asks the user to let the app run in the background without limits:
     * otherwise Doze cuts its connections, and Android may refuse to start
     * the service again. Called from Rust.
     */
    // For chat apps without a push service of the system's, as here.
    @SuppressLint("BatteryLife")
    public static void askUnrestricted() {
        MainActivity activity = MainActivity.current();
        if (activity == null) return;
        PowerManager power = activity.getSystemService(PowerManager.class);
        if (power.isIgnoringBatteryOptimizations(activity.getPackageName())) return;
        activity.runOnUiThread(() -> {
            try {
                activity.startActivity(new Intent(
                        Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                        Uri.parse("package:" + activity.getPackageName())));
            } catch (ActivityNotFoundException e) {
                Log.w(BuildConfig.FLAVOR, "cannot ask to run without battery limits", e);
            }
        });
    }

    /** The device started, or the app was updated. */
    @Override public void onReceive(Context context, Intent intent) {
        String action = intent.getAction();
        if (!Intent.ACTION_BOOT_COMPLETED.equals(action)
                && !Intent.ACTION_MY_PACKAGE_REPLACED.equals(action)) {
            return;
        }
        boolean goesOn = ConnectionService.goesOn(context);
        if (goesOn) ConnectionService.stay(context);
        // Sharing where the user is, only the accounts that do so run.
        if (isOn(context)) return;
        if (Intent.ACTION_BOOT_COMPLETED.equals(action)) {
            for (String account : Push.accounts(context)) {
                EndpointJob.scheduleCatchUp(context, account);
            }
        }
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }
}
