// SPDX-License-Identifier: GPL-3.0-or-later
package rocks.conflux.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.service.notification.StatusBarNotification;
import android.util.Log;

/**
 * Message notifications, one per conversation or thread under its tag. Called from
 * Rust on any thread.
 */
public final class Notifications {
    static final String MESSAGES = "messages";
    static final String CONNECTION = "connection";
    /** The extra naming the tag of the notification that opened the activity. */
    static final String EXTRA_TAG = "rocks.conflux.app.NOTIFICATION_TAG";
    /** Message notifications go under their tag with this id. */
    private static final int MESSAGE_ID = 1;

    private Notifications() {}

    /** Shows a message notification, replacing the one under the same tag. */
    public static void show(String tag, String title, String body) {
        Context context = ConfluxActivity.appContext();
        if (context == null) {
            Log.w("conflux", "no context to notify from");
            return;
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        ensureChannels(context, manager);
        Intent open = new Intent(context, ConfluxActivity.class)
                .putExtra(EXTRA_TAG, tag)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        // One pending intent per conversation or thread, each with its own tag.
        PendingIntent pending = PendingIntent.getActivity(context, tag.hashCode(), open,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(context, MESSAGES)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setCategory(Notification.CATEGORY_MESSAGE)
                .setShowWhen(true)
                .setAutoCancel(true)
                .setContentIntent(pending)
                .build();
        manager.notify(tag, MESSAGE_ID, notification);
    }

    /** Removes the message notification under the tag, if one is showing. */
    public static void dismiss(String tag) {
        Context context = ConfluxActivity.appContext();
        if (context == null) return;
        context.getSystemService(NotificationManager.class).cancel(tag, MESSAGE_ID);
    }

    /**
     * Removes every message notification of the account. Takes a context,
     * as pushes arrive without the app running.
     */
    static void dismissAccount(Context context, String account) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        // Tags are the account and the conversation, a newline between.
        String prefix = account + "\n";
        for (StatusBarNotification shown : manager.getActiveNotifications()) {
            String tag = shown.getTag();
            if (shown.getId() == MESSAGE_ID && tag != null && tag.startsWith(prefix)) {
                manager.cancel(tag, MESSAGE_ID);
            }
        }
    }

    static void ensureChannels(Context context, NotificationManager manager) {
        NotificationChannel messages = new NotificationChannel(MESSAGES,
                context.getString(R.string.channel_messages),
                NotificationManager.IMPORTANCE_HIGH);
        messages.setDescription(context.getString(R.string.channel_messages_description));
        NotificationChannel connection = new NotificationChannel(CONNECTION,
                context.getString(R.string.channel_connection),
                NotificationManager.IMPORTANCE_MIN);
        connection.setDescription(context.getString(R.string.channel_connection_description));
        connection.setShowBadge(false);
        // Creating a channel that exists only updates its name and description.
        manager.createNotificationChannel(messages);
        manager.createNotificationChannel(connection);
    }
}
