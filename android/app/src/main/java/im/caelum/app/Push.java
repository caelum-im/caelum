// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.app.Activity;
import android.content.Context;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

import java.util.Objects;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;

import org.unifiedpush.android.connector.UnifiedPush;
import org.unifiedpush.android.connector.data.PublicKeySet;
import org.unifiedpush.android.connector.data.PushEndpoint;

import kotlin.Unit;

/**
 * Push endpoints through UnifiedPush, one per account (the account's ID is
 * the UnifiedPush instance), from the distributor the user chose. Without
 * a distributor nothing is pushed, and the app stays connected instead.
 *
 * An account whose pushes are signed (VAPID, as an XMPP account's push app
 * server does) registers with the key, kept here between runs, so that the
 * distributor can refuse pushes to its endpoint from anyone else.
 */
public final class Push {
    /** Whether the Rust library is loaded, to hand it endpoints. */
    static volatile boolean nativeLoaded;
    /** The accounts asked for an endpoint in this run. */
    private static final Set<String> registered = ConcurrentHashMap.newKeySet();
    private static final String KEYS = "push-keys";
    /** The accounts that have an endpoint, kept between runs. */
    private static final String ACCOUNTS = "push-accounts";

    private Push() {}

    /**
     * Asks for an endpoint for the account. Called from Rust each time the
     * app starts; the distributor answers with the endpoint, new or not.
     */
    public static void register(String account) {
        Context context = MainActivity.appContext();
        if (context == null) return;
        registered.add(account);
        new Handler(Looper.getMainLooper()).post(() -> {
            // With an activity, the user may be asked which distributor to
            // use when there are several and none is the default.
            Activity activity = MainActivity.current();
            Context asking = activity != null ? activity : context;
            UnifiedPush.tryUseCurrentOrDefaultDistributor(asking, found -> {
                if (found) {
                    String key = keys(context).getString(account, null);
                    try {
                        UnifiedPush.register(context, account, BuildConfig.NAME, key);
                    } catch (RuntimeException e) {
                        // A key UnifiedPush cannot take: register without.
                        Log.w(BuildConfig.FLAVOR, "cannot register with the push key", e);
                        UnifiedPush.register(context, account, BuildConfig.NAME, null);
                    }
                } else {
                    Log.i(BuildConfig.FLAVOR, "no UnifiedPush distributor; staying connected instead");
                    // A pusher left from an earlier distributor would push
                    // to nowhere.
                    gone(context, account);
                }
                return Unit.INSTANCE;
            });
        });
    }

    /** Gives the account's endpoint up. Called from Rust. */
    public static void unregister(String account) {
        Context context = MainActivity.appContext();
        if (context == null) return;
        Notifications.dismissAccount(context, account);
        Notifications.forgetAccount(context, account);
        registered.remove(account);
        keys(context).edit().remove(account).apply();
        accountsKept(context).edit().remove(account).apply();
        UnifiedPush.unregister(context, account);
    }

    /**
     * The key the account's pushes are signed with, or null for none.
     * Called from Rust when the account learns it; registers the account
     * again if the key changed, as the distributor ties the endpoint to it.
     */
    public static void setKey(String account, String key) {
        Context context = MainActivity.appContext();
        if (context == null) return;
        SharedPreferences keys = keys(context);
        if (Objects.equals(keys.getString(account, null), key)) return;
        if (key == null) {
            keys.edit().remove(account).apply();
        } else {
            keys.edit().putString(account, key).apply();
        }
        if (registered.contains(account)) register(account);
    }

    /**
     * The name of the distributor that took the app's registrations, as the
     * launcher shows it, or null while there is none. Called from Rust.
     */
    public static String distributorName() {
        Context context = MainActivity.appContext();
        if (context == null) return null;
        String distributor = UnifiedPush.getAckDistributor(context);
        if (distributor == null) return null;
        PackageManager packages = context.getPackageManager();
        try {
            return packages.getApplicationLabel(
                    packages.getApplicationInfo(distributor, 0)).toString();
        } catch (PackageManager.NameNotFoundException e) {
            // Uninstalled just now.
            return null;
        }
    }

    private static SharedPreferences keys(Context context) {
        return context.getSharedPreferences(KEYS, Context.MODE_PRIVATE);
    }

    private static SharedPreferences accountsKept(Context context) {
        return context.getSharedPreferences(ACCOUNTS, Context.MODE_PRIVATE);
    }

    /** The accounts that have an endpoint. */
    static Set<String> accounts(Context context) {
        return accountsKept(context).getAll().keySet();
    }

    /**
     * The distributor gave the account an endpoint, with the keys to
     * encrypt pushes for it when it gave them. It may do so at any time, as
     * when the endpoint expires, and pushes to the old one stop arriving:
     * without the UI, the account runs in the background to tell its
     * server.
     */
    static void endpoint(Context context, String account, PushEndpoint endpoint) {
        PublicKeySet keys = endpoint.getPubKeySet();
        changed(context, account, endpoint.getUrl(),
                keys == null ? null : keys.getPubKey(),
                keys == null ? null : keys.getAuth());
    }

    /** The account has no endpoint any more. */
    static void gone(Context context, String account) {
        changed(context, account, null, null, null);
    }

    private static void changed(
            Context context, String account, String url, String p256dh, String auth) {
        SharedPreferences.Editor kept = accountsKept(context).edit();
        if (url == null) kept.remove(account).apply();
        else kept.putBoolean(account, true).apply();
        if (nativeLoaded && nativeEndpoint(account, url, p256dh, auth)) return;
        EndpointJob.schedule(context, account, url, p256dh, auth);
    }

    /** Hands the endpoint to the UI; false when the UI does not run. */
    private static native boolean nativeEndpoint(
            String account, String endpoint, String p256dh, String auth);
}
