// SPDX-License-Identifier: GPL-3.0-or-later
package rocks.conflux.app;

import android.app.Notification;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

/**
 * Keeps the app's process, and so its chat connections, running while the
 * activity is in the background. It does nothing itself: a foreground
 * service only raises the process's priority and keeps network access in
 * Doze. Removing the app from the recent apps still quits it.
 *
 * <p>A push while the app does not run starts it too, to wake the app in the
 * background: the Rust library then runs the pushed account without the
 * UI, notifies what the push was about and stops the service again.
 */
public class ConnectionService extends Service {
    private static final int ID = 2;
    private static final String ACTION_WAKE = "rocks.conflux.app.WAKE";
    private static final String EXTRA_ACCOUNT = "account";
    private static final String EXTRA_CONTENT = "content";
    /** Must match the library NativeActivity loads (see build.gradle.kts). */
    private static final String LIBRARY = "conflux_android";

    /**
     * Wakes the app for a push to the account. The distributor raised the
     * app to the foreground for a few seconds, long enough to start the
     * service.
     */
    static void wake(Context context, String account, byte[] content) {
        Intent intent = new Intent(context, ConnectionService.class)
                .setAction(ACTION_WAKE)
                .putExtra(EXTRA_ACCOUNT, account)
                .putExtra(EXTRA_CONTENT, content);
        try {
            context.startForegroundService(intent);
        } catch (RuntimeException e) {
            // Without the service, Android may stop the process soon; try.
            Log.w("conflux", "cannot start the service for a push", e);
            wakeNative(context, account, content);
        }
    }

    private static void wakeNative(Context context, String account, byte[] content) {
        loadNative(context);
        nativeWake(context, context.getFilesDir().getAbsolutePath(), account, content);
    }

    /**
     * Has the account tell its server of its new endpoint, or that it has
     * none, without the UI: the Rust library runs it in the background as
     * for a push. For {@link EndpointJob}, which keeps the process running.
     */
    static void endpointNative(
            Context context, String account, String url, String p256dh, String auth) {
        loadNative(context);
        nativeEndpoint(context, context.getFilesDir().getAbsolutePath(),
                account, url, p256dh, auth);
    }

    private static void loadNative(Context context) {
        ConfluxActivity.useContext(context);
        System.loadLibrary(LIBRARY);
        Push.nativeLoaded = true;
    }

    /** Starts the service while accounts are signed in. Called from Rust. */
    public static void setRunning(boolean running) {
        Context context = ConfluxActivity.appContext();
        if (context == null) return;
        Intent intent = new Intent(context, ConnectionService.class);
        if (!running) {
            context.stopService(intent);
            // The accounts running in the background stopped.
            EndpointJob.finishAll();
            return;
        }
        ConfluxActivity.requestNotificationPermission();
        try {
            context.startForegroundService(intent);
        } catch (RuntimeException e) {
            // Android 12+ refuses to start one from the background.
            Log.w("conflux", "cannot keep the connections running", e);
        }
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        boolean wake = intent != null && ACTION_WAKE.equals(intent.getAction());
        NotificationManager manager = getSystemService(NotificationManager.class);
        Notifications.ensureChannels(this, manager);
        PendingIntent open = PendingIntent.getActivity(this, 0,
                new Intent(this, ConfluxActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, Notifications.CONNECTION)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(getString(wake ? R.string.checking : R.string.connected))
                .setContentText(getString(wake ? R.string.checking_detail : R.string.connected_detail))
                .setCategory(Notification.CATEGORY_SERVICE)
                .setOngoing(true)
                .setContentIntent(open)
                .build();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(ID, notification);
        }
        if (wake) {
            wakeNative(this, intent.getStringExtra(EXTRA_ACCOUNT),
                    intent.getByteArrayExtra(EXTRA_CONTENT));
        }
        // The app starts the service again when it runs again; nothing would
        // connect in a process Android restarted for the service alone.
        return START_NOT_STICKY;
    }

    @Override public void onTaskRemoved(Intent rootIntent) {
        stopSelf();
    }

    @Override public IBinder onBind(Intent intent) {
        return null;
    }

    private static native void nativeWake(
            Context context, String filesDir, String account, byte[] content);

    private static native void nativeEndpoint(Context context, String filesDir,
            String account, String endpoint, String p256dh, String auth);
}
