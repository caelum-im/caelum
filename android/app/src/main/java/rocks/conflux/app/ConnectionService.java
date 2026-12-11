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
 */
public class ConnectionService extends Service {
    private static final int ID = 2;

    /** Starts the service while accounts are signed in. Called from Rust. */
    public static void setRunning(boolean running) {
        Context context = ConfluxActivity.appContext();
        if (context == null) return;
        Intent intent = new Intent(context, ConnectionService.class);
        if (!running) {
            context.stopService(intent);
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
        NotificationManager manager = getSystemService(NotificationManager.class);
        Notifications.ensureChannels(this, manager);
        PendingIntent open = PendingIntent.getActivity(this, 0,
                new Intent(this, ConfluxActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, Notifications.CONNECTION)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(getString(R.string.connected))
                .setContentText(getString(R.string.connected_detail))
                .setCategory(Notification.CATEGORY_SERVICE)
                .setOngoing(true)
                .setContentIntent(open)
                .build();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
        } else {
            startForeground(ID, notification);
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
}
