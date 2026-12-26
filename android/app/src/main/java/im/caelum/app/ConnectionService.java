// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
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
 * Doze. Removing the app from the recent apps still quits it, unless the user
 * chose to stay connected ({@link StayConnected}): then Android starts the
 * service again in a new process, where the Rust library runs the accounts
 * without the UI until the app opens. So it does while the user shares their
 * live location, if they allow that while the app is closed, for as long as
 * they share it.
 *
 * <p>A push while the app does not run starts it too, to wake the app in the
 * background: the Rust library then runs the pushed account without the
 * UI, notifies what the push was about and stops the service again. A
 * notification's Mark as read and Reply buttons start it the same way, or hand
 * the answer to the UI when it runs.
 *
 * <p>In a call it says so, and lets the app use the microphone and the
 * camera, and share the screen, while in the background.
 */
public class ConnectionService extends Service {
    private static final int ID = 2;
    private static final String ACTION_WAKE = "im.caelum.app.WAKE";
    /** A message notification's button was pressed (see {@link Notifications}). */
    static final String ACTION_ANSWER = "im.caelum.app.ANSWER";
    private static final String EXTRA_ACCOUNT = "account";
    private static final String EXTRA_CONTENT = "content";
    /** Must match the library NativeActivity loads (see build.gradle.kts). */
    private static final String LIBRARY = BuildConfig.FLAVOR + "_android";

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
            Log.w(BuildConfig.FLAVOR, "cannot start the service for a push", e);
            wakeNative(context, account, content);
        }
    }

    static void wakeNative(Context context, String account, byte[] content) {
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
        MainActivity.useContext(context);
        System.loadLibrary(LIBRARY);
        Push.nativeLoaded = true;
    }

    /**
     * Whether accounts go on once the app is closed: all of them, or those
     * that share where the user is.
     */
    static boolean goesOn(Context context) {
        if (StayConnected.isOn(context)) return true;
        if (!Whereabouts.alsoClosed(context)) return false;
        if (following) return true;
        loadNative(context);
        return nativeSharing(context, context.getFilesDir().getAbsolutePath());
    }

    /** Has the service find out anew whether it goes on. */
    static void sharesChanged(Context context) {
        if (instance == null) return;
        try {
            context.startForegroundService(new Intent(context, ConnectionService.class));
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "the live location may end with the app", e);
        }
    }

    /** Starts the accounts without the UI, to stay connected. */
    static void stay(Context context) {
        try {
            context.startForegroundService(new Intent(context, ConnectionService.class));
        } catch (RuntimeException e) {
            // Android 12+ may refuse while battery limits apply.
            Log.w(BuildConfig.FLAVOR, "cannot stay connected in the background", e);
        }
    }

    /** Starts the service while accounts are signed in. Called from Rust. */
    public static void setRunning(boolean running) {
        Context context = MainActivity.appContext();
        if (context == null) return;
        Intent intent = new Intent(context, ConnectionService.class);
        if (!running) {
            context.stopService(intent);
            // The accounts running in the background stopped.
            EndpointJob.finishAll();
            return;
        }
        MainActivity.requestNotificationPermission();
        try {
            context.startForegroundService(intent);
        } catch (RuntimeException e) {
            // Android 12+ refuses to start one from the background.
            Log.w(BuildConfig.FLAVOR, "cannot keep the connections running", e);
        }
    }

    /**
     * The user shares where they go ({@link Whereabouts}), which Android tells
     * an app in the background only through a service that says so.
     */
    private static boolean following;

    /** Starts the service again, for its notification to say so. */
    static void setFollowing(Context context, boolean on) {
        if (following == on) return;
        following = on;
        if (instance == null && !on) return;
        if (instance != null && MainActivity.current() == null) {
            // Android 12+ starts no service from the background, though this
            // one runs.
            instance.runInForeground(R.string.connected, R.string.connected_detail);
            return;
        }
        try {
            context.startForegroundService(new Intent(context, ConnectionService.class));
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "cannot follow the device in the background", e);
        }
    }

    /** A call began or ended, or its camera or a shared screen turned on or off. */
    static void callChanged(Context context) {
        if (instance != null) {
            instance.runInForeground(R.string.connected, R.string.connected_detail);
            return;
        }
        if (Calls.with() == null) return;
        try {
            context.startForegroundService(new Intent(context, ConnectionService.class));
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "a call cannot go on in the background", e);
        }
    }

    /** Declines the call whose notification has the tag. */
    static void decline(Context context, String tag) {
        Intent intent = new Intent(context, ConnectionService.class)
                .setAction(ACTION_ANSWER)
                .putExtra(Notifications.EXTRA_TAG, tag)
                .putExtra(Notifications.EXTRA_ANSWER, Notifications.ANSWER_DECLINE);
        try {
            context.startForegroundService(intent);
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "cannot decline a call", e);
        }
    }

    /** The service while it runs. */
    private static ConnectionService instance;

    @Override public void onDestroy() {
        if (instance == this) instance = null;
        super.onDestroy();
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? null : intent.getAction();
        boolean wake = ACTION_WAKE.equals(action);
        // Without the activity, the answer starts the account in the background.
        boolean answer = ACTION_ANSWER.equals(action);
        boolean answering = answer && MainActivity.current() == null;
        boolean stay = goesOn(this);
        // Staying connected, it goes on after what it does now.
        int title = stay ? R.string.connected
                : wake ? R.string.checking
                : answering ? R.string.answering : R.string.connected;
        int detail = stay ? R.string.connected_detail
                : wake ? R.string.checking_detail
                : answering ? R.string.answering_detail : R.string.connected_detail;
        runInForeground(title, detail);
        if (wake) {
            wakeNative(this, intent.getStringExtra(EXTRA_ACCOUNT),
                    intent.getByteArrayExtra(EXTRA_CONTENT));
        }
        if (answer) answer(intent);
        // Unless the user chose to stay connected, the app starts the service
        // again when it runs again; nothing would connect in a process
        // Android restarted for the service alone.
        return stay ? START_STICKY : START_NOT_STICKY;
    }

    /**
     * To stay connected, or to share where the user is, the accounts run without the UI when Android made
     * the service without the activity: after the app was closed, or the
     * device started. This is where to begin, as Android 16 starts a sticky
     * service again without calling onStartCommand.
     */
    @Override public void onCreate() {
        super.onCreate();
        instance = this;
        if (MainActivity.current() != null || !goesOn(this)) return;
        runInForeground(R.string.connected, R.string.connected_detail);
        loadNative(this);
        nativeStay(this, getFilesDir().getAbsolutePath());
    }

    private void runInForeground(int title, int detail) {
        NotificationManager manager = getSystemService(NotificationManager.class);
        Notifications.ensureChannels(this, manager);
        PendingIntent open = PendingIntent.getActivity(this, 0,
                new Intent(this, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE);
        String with = Calls.with();
        String tag = Calls.notificationTag();
        boolean inCall = with != null && tag != null;
        Notification.Builder builder = new Notification.Builder(
                this, inCall ? Notifications.IN_CALL : Notifications.CONNECTION)
                .setSmallIcon(R.drawable.ic_notification)
                .setOngoing(true)
                .setContentIntent(open);
        if (inCall) {
            Notifications.inCall(this, builder, with, tag);
        } else {
            builder.setContentTitle(getString(title))
                    .setContentText(getString(following ? R.string.following_detail : detail))
                    .setCategory(Notification.CATEGORY_SERVICE);
        }
        try {
            startForeground(ID, builder, uses(inCall));
        } catch (SecurityException e) {
            // The user took a permission back, or the app is not in front.
            Log.w(BuildConfig.FLAVOR, "cannot use the device in the background", e);
            startForeground(ID, builder, 0);
        } catch (IllegalStateException e) {
            // Android 12+ may refuse this to a service it started again
            // while battery limits apply. Go on as long as it lets us.
            Log.w(BuildConfig.FLAVOR, "cannot run in the foreground", e);
        }
    }

    /** What of the device the service uses now, as Android wants to know. */
    private int uses(boolean inCall) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return 0;
        int uses = following ? ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION : 0;
        // Only for as long as the user lets it: Android checks that.
        if (inCall && CallScreen.isOn()) {
            uses |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION;
        }
        if (!inCall || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return uses;
        if (Calls.allowed(Manifest.permission.RECORD_AUDIO)) {
            uses |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
        }
        if (Calls.films() && Calls.allowed(Manifest.permission.CAMERA)) {
            uses |= ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA;
        }
        return uses;
    }

    private void startForeground(int id, Notification.Builder builder, int uses) {
        Notification notification = builder.build();
        // Before Android 14 nothing asks what else the service is for.
        int type = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                ? ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE : 0;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(id, notification, type | uses);
        } else {
            startForeground(id, notification);
        }
    }

    /**
     * Passes a notification's button on to the Rust library, and removes the
     * notification: a reply leaves it waiting otherwise.
     */
    private void answer(Intent intent) {
        String tag = intent.getStringExtra(Notifications.EXTRA_TAG);
        String kind = intent.getStringExtra(Notifications.EXTRA_ANSWER);
        String reply = Notifications.replyText(intent);
        if (tag == null || kind == null) return;
        if (Notifications.ANSWER_REPLY.equals(kind) && (reply == null || reply.trim().isEmpty())) {
            return;
        }
        if (reply != null) Notifications.replied(this, tag, reply);
        else Notifications.cancel(this, tag);
        loadNative(this);
        nativeAnswer(this, getFilesDir().getAbsolutePath(), tag, kind, reply);
    }

    @Override public void onTaskRemoved(Intent rootIntent) {
        // The app ends its process with the activity. To go on, Android
        // starts this service again in a new one.
        if (!goesOn(this)) stopSelf();
    }

    @Override public IBinder onBind(Intent intent) {
        return null;
    }

    private static native void nativeWake(
            Context context, String filesDir, String account, byte[] content);

    private static native void nativeStay(Context context, String filesDir);

    /** Whether an account shares where the user is now. */
    private static native boolean nativeSharing(Context context, String filesDir);

    private static native void nativeAnswer(Context context, String filesDir,
            String tag, String kind, String reply);

    private static native void nativeEndpoint(Context context, String filesDir,
            String account, String endpoint, String p256dh, String auth);
}
