// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.annotation.TargetApi;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.app.RemoteInput;
import android.content.Context;
import android.content.Intent;
import android.content.LocusId;
import android.content.pm.ShortcutInfo;
import android.content.pm.ShortcutManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.os.Build;
import android.os.Bundle;
import android.provider.Settings;
import android.service.notification.StatusBarNotification;
import android.util.Log;

import java.util.ArrayList;
import java.util.List;

/**
 * Message notifications, one per conversation or thread under its tag, with
 * Mark as read and Reply, and those of calls that ring. Called from Rust on
 * any thread.
 */
public final class Notifications {
    static final String MESSAGES = "messages";
    /** Messages that the account's settings give no sound. */
    static final String QUIET_MESSAGES = "quiet-messages";
    static final String CONNECTION = "connection";
    /** Calls that ring, and the call the user is in. */
    static final String CALLS = "calls";
    static final String IN_CALL = "in-call";
    /** The extra naming the tag of the notification that opened the activity. */
    static final String EXTRA_TAG = "im.caelum.app.NOTIFICATION_TAG";
    /** Which button of a notification the user pressed, for {@link ConnectionService}. */
    static final String EXTRA_ANSWER = "im.caelum.app.NOTIFICATION_ANSWER";
    static final String ANSWER_READ = "read";
    static final String ANSWER_REPLY = "reply";
    /** The user takes a call, which opens the activity. */
    static final String ANSWER_TAKE = "take";
    /** Takes a call while the device stays locked (see {@link IncomingCallActivity}). */
    static final String ANSWER_TAKE_LOCKED = "take-locked";
    /** The user declines a call, or hangs up. */
    static final String ANSWER_DECLINE = "decline";
    /** The key of the reply's text in the reply action's results. */
    private static final String KEY_REPLY = "reply";
    /** Message notifications go under their tag with this id. */
    private static final int MESSAGE_ID = 1;
    /** Those of calls with this one; {@link ConnectionService} has 2. */
    private static final int CALL_ID = 3;
    /** Longer than any call rings, in milliseconds. */
    private static final long RINGS_FOR = 120_000;

    static final AudioAttributes RINGS = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE)
            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
            .build();
    /** Silence and vibration in turn, in milliseconds. */
    static final long[] VIBRATION = {0, 1000, 1000};

    private static final int ALL_SHORTCUTS =
            ShortcutManager.FLAG_MATCH_DYNAMIC | ShortcutManager.FLAG_MATCH_CACHED;

    private Notifications() {}

    /**
     * Shows a message notification, replacing the one under the same tag.
     * An actionable one has the buttons, and one without sound goes to a
     * channel of its own; the picture, of who it is from, is a PNG or null.
     * The sender is null where the title already names them.
     */
    public static void show(String tag, String title, String sender, String text,
            boolean actionable, boolean sound, byte[] picture) {
        Context context = MainActivity.appContext();
        if (context == null) {
            Log.w(BuildConfig.FLAVOR, "no context to notify from");
            return;
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        ensureChannels(context, manager);
        // One pending intent per conversation or thread, each with its own tag.
        PendingIntent pending = PendingIntent.getActivity(context, tag.hashCode(),
                opening(context, tag),
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        String body = sender == null ? text : sender + ": " + text;
        // Null, for no icon, if it cannot be read.
        Bitmap face = picture == null
                ? null : BitmapFactory.decodeByteArray(picture, 0, picture.length);
        Notification.Builder builder = new Notification.Builder(
                context, sound ? MESSAGES : QUIET_MESSAGES)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setCategory(Notification.CATEGORY_MESSAGE)
                .setShowWhen(true)
                .setAutoCancel(true)
                .setContentIntent(pending);
        if (face != null) builder.setLargeIcon(face);
        if (actionable) {
            // Invitations and the like are not from a conversation yet.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                asConversation(context, builder, tag, title, sender, text, face);
            }
            builder.addAction(markReadAction(context, tag))
                    .addAction(replyAction(context, tag));
        }
        manager.notify(tag, MESSAGE_ID, builder.build());
    }

    /**
     * Has a notification show as Android does conversations: with the picture
     * in front and the app's icon in its corner. From Android 11 on, that
     * takes a shortcut to the conversation too.
     */
    @TargetApi(Build.VERSION_CODES.P)
    private static void asConversation(Context context, Notification.Builder builder,
            String tag, String title, String sender, String text, Bitmap face) {
        boolean group = sender != null;
        String name = group ? sender : title;
        Person.Builder from = new Person.Builder().setName(name.isEmpty() ? "?" : name);
        if (face != null) from.setIcon(Icon.createWithBitmap(face));
        Person person = from.build();
        Person user = new Person.Builder().setName(context.getString(R.string.you)).build();
        Notification.MessagingStyle style = new Notification.MessagingStyle(user)
                .setGroupConversation(group)
                .addMessage(text, System.currentTimeMillis(), person);
        if (group) style.setConversationTitle(title);
        builder.setStyle(style);
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;

        ShortcutManager shortcuts = context.getSystemService(ShortcutManager.class);
        // Threads belong to their conversation.
        String[] parts = tag.split("\n");
        String conversation = parts[0] + "\n" + parts[1];
        String id = shortcutId(conversation);
        LocusId locus = new LocusId(id);
        ShortcutInfo.Builder shortcut = new ShortcutInfo.Builder(context, id)
                .setShortLabel(title.isEmpty() ? "?" : title)
                .setLongLived(true)
                .setLocusId(locus)
                .setIntent(opening(context, conversation).setAction(Intent.ACTION_VIEW));
        if (!group) {
            shortcut.setPerson(person);
            // A group's would be whoever wrote last.
            if (face != null) shortcut.setIcon(Icon.createWithBitmap(face));
        }
        try {
            // Without a picture this time, the shortcut keeps the one it has.
            if (group || face != null || !hasShortcut(shortcuts, id)) {
                shortcuts.pushDynamicShortcut(shortcut.build());
            }
            builder.setShortcutId(id).setLocusId(locus);
        } catch (RuntimeException e) {
            // As when the user has not unlocked the device since it started.
            Log.w(BuildConfig.FLAVOR, "no shortcut to the conversation", e);
        }
    }

    /** The shortcut to the conversation that a tag without a thread names. */
    private static String shortcutId(String conversation) {
        return conversation.replace('\n', ' ');
    }

    @TargetApi(Build.VERSION_CODES.R)
    private static boolean hasShortcut(ShortcutManager shortcuts, String id) {
        for (ShortcutInfo shortcut : shortcuts.getShortcuts(ALL_SHORTCUTS)) {
            if (shortcut.getId().equals(id)) return true;
        }
        return false;
    }

    /** Removes the shortcuts to the account's conversations. */
    static void forgetAccount(Context context, String account) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;
        ShortcutManager shortcuts = context.getSystemService(ShortcutManager.class);
        try {
            List<String> ids = new ArrayList<>();
            for (ShortcutInfo shortcut : shortcuts.getShortcuts(ALL_SHORTCUTS)) {
                if (shortcut.getId().startsWith(shortcutId(account + "\n"))) {
                    ids.add(shortcut.getId());
                }
            }
            if (!ids.isEmpty()) shortcuts.removeLongLivedShortcuts(ids);
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "cannot remove the account's shortcuts", e);
        }
    }

    /**
     * Shows who calls, over the lock screen too, and rings until it is
     * removed, unless the user is in another call.
     */
    public static void ring(String tag, String name, String kind, byte[] picture) {
        Context context = MainActivity.appContext();
        if (context == null) {
            Log.w(BuildConfig.FLAVOR, "no context to notify from");
            return;
        }
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        ensureChannels(context, manager);
        int fixed = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
        PendingIntent open = PendingIntent.getActivity(context, tag.hashCode(),
                opening(context, tag), fixed);
        PendingIntent take = PendingIntent.getActivity(context,
                (tag + "\n" + ANSWER_TAKE).hashCode(), answering(context, tag), fixed);
        PendingIntent decline = answerIntent(
                context, tag, ANSWER_DECLINE, PendingIntent.FLAG_IMMUTABLE);
        PendingIntent locked = PendingIntent.getActivity(context, tag.hashCode(),
                IncomingCallActivity.intent(context, tag, name, kind, picture), fixed);
        Notification.Builder builder = new Notification.Builder(context, CALLS)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(name)
                .setContentText(kind)
                .setCategory(Notification.CATEGORY_CALL)
                .setOngoing(true)
                .setTimeoutAfter(RINGS_FOR)
                .setContentIntent(open)
                .setFullScreenIntent(locked, true);
        if (picture != null) {
            builder.setLargeIcon(BitmapFactory.decodeByteArray(picture, 0, picture.length));
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setStyle(Notification.CallStyle.forIncomingCall(
                    person(name, picture), decline, take));
        } else {
            builder.addAction(button(context, R.string.action_decline, decline))
                    .addAction(button(context, R.string.action_answer, take));
        }
        boolean rings = Calls.isRinging();
        if (!rings) {
            // Only the summary of a group sounds, and this one has none.
            builder.setGroup("quiet").setGroupAlertBehavior(Notification.GROUP_ALERT_SUMMARY);
        }
        Notification notification = builder.build();
        if (rings) notification.flags |= Notification.FLAG_INSISTENT;
        manager.notify(tag, CALL_ID, notification);
    }

    /** Opens the app where the notification under the tag is about. */
    static Intent opening(Context context, String tag) {
        return new Intent(context, MainActivity.class)
                .putExtra(EXTRA_TAG, tag)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
    }

    /** Opens the app and takes the call. */
    static Intent answering(Context context, String tag) {
        return opening(context, tag).putExtra(EXTRA_ANSWER, ANSWER_TAKE);
    }

    /**
     * Has the notification of {@link ConnectionService} be about the call the
     * user is in.
     */
    static void inCall(Context context, Notification.Builder builder, String name, String tag) {
        PendingIntent end = answerIntent(
                context, tag, ANSWER_DECLINE, PendingIntent.FLAG_IMMUTABLE);
        builder.setContentTitle(name)
                .setContentText(context.getString(R.string.in_call))
                .setCategory(Notification.CATEGORY_CALL);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setStyle(Notification.CallStyle.forOngoingCall(person(name, null), end));
        } else {
            builder.addAction(button(context, R.string.action_hang_up, end));
        }
    }

    private static Person person(String name, byte[] picture) {
        Person.Builder person = new Person.Builder()
                .setName(name.isEmpty() ? "?" : name)
                .setImportant(true);
        if (picture != null) {
            person.setIcon(Icon.createWithData(picture, 0, picture.length));
        }
        return person.build();
    }

    private static Notification.Action button(Context context, int label, PendingIntent then) {
        return new Notification.Action.Builder(
                Icon.createWithResource(context, R.drawable.ic_notification),
                context.getString(label), then).build();
    }

    /** Whether a call's notification is showing. */
    static boolean showsCall(Context context) {
        return showsCall(context, null);
    }

    /** Whether that of the call under the tag is. */
    static boolean showsCall(Context context, String tag) {
        for (StatusBarNotification shown :
                context.getSystemService(NotificationManager.class).getActiveNotifications()) {
            if (shown.getId() == CALL_ID && (tag == null || tag.equals(shown.getTag()))) {
                return true;
            }
        }
        return false;
    }

    private static Notification.Action markReadAction(Context context, String tag) {
        Notification.Action.Builder action = new Notification.Action.Builder(
                Icon.createWithResource(context, R.drawable.ic_notification),
                context.getString(R.string.action_mark_read),
                answerIntent(context, tag, ANSWER_READ, PendingIntent.FLAG_IMMUTABLE));
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            action.setSemanticAction(Notification.Action.SEMANTIC_ACTION_MARK_AS_READ);
        }
        return action.build();
    }

    private static Notification.Action replyAction(Context context, String tag) {
        RemoteInput input = new RemoteInput.Builder(KEY_REPLY)
                .setLabel(context.getString(R.string.reply_label))
                .build();
        // The system writes the reply into the intent, so it must be mutable.
        int mutable = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
                ? PendingIntent.FLAG_MUTABLE : 0;
        Notification.Action.Builder action = new Notification.Action.Builder(
                Icon.createWithResource(context, R.drawable.ic_notification),
                context.getString(R.string.action_reply),
                answerIntent(context, tag, ANSWER_REPLY, mutable))
                .addRemoteInput(input)
                // Smart replies would put words in the user's mouth.
                .setAllowGeneratedReplies(false);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            action.setSemanticAction(Notification.Action.SEMANTIC_ACTION_REPLY);
        }
        return action.build();
    }

    /**
     * Hands a button press to {@link ConnectionService}, which may start the
     * account in the background: pressing a notification's button lets an
     * app start a foreground service.
     */
    private static PendingIntent answerIntent(
            Context context, String tag, String answer, int mutability) {
        Intent intent = new Intent(context, ConnectionService.class)
                .setAction(ConnectionService.ACTION_ANSWER)
                .putExtra(EXTRA_TAG, tag)
                .putExtra(EXTRA_ANSWER, answer);
        // One per conversation or thread and button.
        return PendingIntent.getForegroundService(context, (tag + "\n" + answer).hashCode(),
                intent, PendingIntent.FLAG_UPDATE_CURRENT | mutability);
    }

    /** The text of a reply typed in a notification, or null. */
    static String replyText(Intent intent) {
        Bundle results = RemoteInput.getResultsFromIntent(intent);
        CharSequence text = results == null ? null : results.getCharSequence(KEY_REPLY);
        return text == null ? null : text.toString();
    }

    /**
     * Removes the notification under the tag. Takes a context, as its
     * buttons work without the app running.
     */
    static void cancel(Context context, String tag) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        manager.cancel(tag, MESSAGE_ID);
        manager.cancel(tag, CALL_ID);
        IncomingCallActivity.over(tag);
    }

    /**
     * Answers a reply typed in the notification under the tag: updates it to
     * show the reply, which ends its spinner, then removes it. Android 15 and
     * later ignore the removal and keep a notification replied in until the
     * user taps or dismisses it; there the update is what tells the user the
     * reply went.
     */
    static void replied(Context context, String tag, String reply) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        for (StatusBarNotification shown : manager.getActiveNotifications()) {
            if (shown.getId() != MESSAGE_ID || !tag.equals(shown.getTag())) continue;
            Notification.Builder updated = Notification.Builder
                    .recoverBuilder(context, shown.getNotification())
                    .setOnlyAlertOnce(true);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
                    && updated.getStyle() instanceof Notification.MessagingStyle) {
                // No sender: the user.
                ((Notification.MessagingStyle) updated.getStyle())
                        .addMessage(reply, System.currentTimeMillis(), (Person) null);
            } else {
                updated.setRemoteInputHistory(new CharSequence[] {reply});
            }
            manager.notify(tag, MESSAGE_ID, updated.build());
        }
        manager.cancel(tag, MESSAGE_ID);
    }

    /** Removes the notification under the tag, if one is showing. */
    public static void dismiss(String tag) {
        Context context = MainActivity.appContext();
        if (context == null) return;
        cancel(context, tag);
    }

    /** Whether a message notification of the account is showing. */
    static boolean showsAccount(Context context, String account) {
        String prefix = account + "\n";
        for (StatusBarNotification shown :
                context.getSystemService(NotificationManager.class).getActiveNotifications()) {
            String tag = shown.getTag();
            if (shown.getId() == MESSAGE_ID && tag != null && tag.startsWith(prefix)) return true;
        }
        return false;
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
        NotificationChannel quiet = new NotificationChannel(QUIET_MESSAGES,
                context.getString(R.string.channel_quiet_messages),
                NotificationManager.IMPORTANCE_HIGH);
        quiet.setDescription(context.getString(R.string.channel_quiet_messages_description));
        quiet.setSound(null, null);
        quiet.enableVibration(false);
        NotificationChannel connection = new NotificationChannel(CONNECTION,
                context.getString(R.string.channel_connection),
                NotificationManager.IMPORTANCE_MIN);
        connection.setDescription(context.getString(R.string.channel_connection_description));
        connection.setShowBadge(false);
        NotificationChannel calls = new NotificationChannel(CALLS,
                context.getString(R.string.channel_calls),
                NotificationManager.IMPORTANCE_HIGH);
        calls.setDescription(context.getString(R.string.channel_calls_description));
        calls.setSound(Settings.System.DEFAULT_RINGTONE_URI, RINGS);
        calls.enableVibration(true);
        calls.setVibrationPattern(VIBRATION);
        calls.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
        NotificationChannel inCall = new NotificationChannel(IN_CALL,
                context.getString(R.string.channel_in_call),
                NotificationManager.IMPORTANCE_LOW);
        inCall.setDescription(context.getString(R.string.channel_in_call_description));
        // Creating a channel that exists only updates its name and description.
        manager.createNotificationChannel(messages);
        manager.createNotificationChannel(quiet);
        manager.createNotificationChannel(connection);
        manager.createNotificationChannel(calls);
        manager.createNotificationChannel(inCall);
    }
}
