// SPDX-License-Identifier: GPL-3.0-or-later
package rocks.conflux.app;

import android.app.Activity;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

import org.unifiedpush.android.connector.UnifiedPush;

import kotlin.Unit;

/**
 * Push endpoints through UnifiedPush, one per account (the account's ID is
 * the UnifiedPush instance), from the distributor the user chose. Without
 * a distributor nothing is pushed, and the app stays connected instead.
 */
public final class Push {
    /** Whether the Rust library is loaded, to hand it endpoints. */
    static volatile boolean nativeLoaded;

    private Push() {}

    /**
     * Asks for an endpoint for the account. Called from Rust each time the
     * app starts; the distributor answers with the endpoint, new or not.
     */
    public static void register(String account) {
        Context context = ConfluxActivity.appContext();
        if (context == null) return;
        new Handler(Looper.getMainLooper()).post(() -> {
            // With an activity, the user may be asked which distributor to
            // use when there are several and none is the default.
            Activity activity = ConfluxActivity.current();
            Context asking = activity != null ? activity : context;
            UnifiedPush.tryUseCurrentOrDefaultDistributor(asking, found -> {
                if (found) {
                    UnifiedPush.register(context, account, "Conflux", null);
                } else {
                    Log.i("conflux", "no UnifiedPush distributor; staying connected instead");
                    // A pusher left from an earlier distributor would push
                    // to nowhere.
                    endpoint(account, null);
                }
                return Unit.INSTANCE;
            });
        });
    }

    /** Gives the account's endpoint up. Called from Rust. */
    public static void unregister(String account) {
        Context context = ConfluxActivity.appContext();
        if (context == null) return;
        UnifiedPush.unregister(context, account);
    }

    /**
     * The distributor gave the account an endpoint, or took it (null). With
     * the app not running, it learns the endpoint when it registers again.
     */
    static void endpoint(String account, String endpoint) {
        if (nativeLoaded) nativeEndpoint(account, endpoint);
    }

    private static native void nativeEndpoint(String account, String endpoint);
}
