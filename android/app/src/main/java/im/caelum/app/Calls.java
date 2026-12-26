// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.annotation.SuppressLint;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.content.Context;
import android.content.pm.PackageManager;
import android.media.AudioAttributes;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.Ringtone;
import android.media.RingtoneManager;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.provider.Settings;
import android.util.Log;
import android.view.WindowManager;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * What calls need of the device besides sound ({@link CallSound}) and
 * pictures ({@link CallCamera}, {@link CallScreen}): ringing, the user's permissions, and where
 * the sound goes. Called from Rust on any thread.
 */
public final class Calls {
    static final int PERMISSION_REQUEST = 9;
    /** How long a notification gets to show, and so to ring, in milliseconds. */
    private static final long NOTIFIES_WITHIN = 400;
    /** How long the user gets to answer whether Caelum may, in milliseconds. */
    private static final long ANSWERS_WITHIN = 60_000;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    private Calls() {}

    // Ringing.

    private static boolean ringing;
    private static Ringtone ringtone;
    private static Vibrator vibrator;

    /**
     * Rings, or stops. The notification of the call rings by itself, so this
     * makes a sound only without one: the app is in front, or may not notify.
     */
    public static synchronized void ring(boolean on) {
        if (ringing == on) return;
        ringing = on;
        if (on) MAIN.postDelayed(Calls::ringAloud, NOTIFIES_WITHIN);
        else silence();
    }

    static synchronized boolean isRinging() {
        return ringing;
    }

    private static synchronized void ringAloud() {
        Context context = MainActivity.appContext();
        if (!ringing || ringtone != null || vibrator != null || context == null) return;
        if (Notifications.showsCall(context)) return;
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        Notifications.ensureChannels(context, manager);
        // As the user set it up for the notifications.
        NotificationChannel channel = manager.getNotificationChannel(Notifications.CALLS);
        if (channel.getImportance() == NotificationManager.IMPORTANCE_NONE) return;
        Uri sound = channel.getSound();
        if (sound != null) ringtone = RingtoneManager.getRingtone(context, sound);
        if (ringtone != null) {
            ringtone.setAudioAttributes(Notifications.RINGS);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) ringtone.setLooping(true);
            ringtone.play();
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) {
                MAIN.postDelayed(Calls::ringAgain, 1000);
            }
        }
        if (channel.shouldVibrate() && vibrates(context)) {
            vibrator = context.getSystemService(Vibrator.class);
            vibrator.vibrate(VibrationEffect.createWaveform(Notifications.VIBRATION, 0),
                    Notifications.RINGS);
        }
    }

    /** Before Android 9 a ringtone sounds once. */
    private static synchronized void ringAgain() {
        if (ringtone == null) return;
        if (!ringtone.isPlaying()) ringtone.play();
        MAIN.postDelayed(Calls::ringAgain, 1000);
    }

    private static boolean vibrates(Context context) {
        int mode = context.getSystemService(AudioManager.class).getRingerMode();
        if (mode != AudioManager.RINGER_MODE_NORMAL) {
            return mode == AudioManager.RINGER_MODE_VIBRATE;
        }
        // Later versions look at the setting themselves.
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                || Settings.System.getInt(context.getContentResolver(),
                        Settings.System.VIBRATE_WHEN_RINGING, 0) != 0;
    }

    private static void silence() {
        if (ringtone != null) ringtone.stop();
        if (vibrator != null) vibrator.cancel();
        ringtone = null;
        vibrator = null;
    }

    // The call the user is in.

    /** Who it is with, and its notification's tag; null without a call. */
    private static String name;
    private static String tag;
    private static boolean pictures;
    private static boolean muted;
    /** They hear each other now. */
    private static boolean talks;
    /** Since when they do, by the clock that counts from the start; 0 before. */
    private static long since;
    /** What the user should know of who could listen in, or null. */
    private static String warning;
    /** The user is asked whether Caelum may use the microphone or camera. */
    private static boolean asking;

    /** A call goes on, or something about it changed. */
    public static void goesOn(String with, boolean films, String notificationTag,
            boolean mutes, boolean hears, String warns) {
        List<String> missing = new ArrayList<>();
        MainActivity activity = MainActivity.current();
        synchronized (Calls.class) {
            boolean starts = name == null;
            boolean turnedOn = films && !pictures;
            if (!notificationTag.equals(tag)) since = 0;
            if (hears && since == 0) since = SystemClock.elapsedRealtime();
            muted = mutes;
            talks = hears;
            warning = warns;
            name = with;
            tag = notificationTag;
            pictures = films;
            // Each is asked for once, when it is needed first.
            if (starts && !allowed(Manifest.permission.RECORD_AUDIO)) {
                missing.add(Manifest.permission.RECORD_AUDIO);
            }
            if ((starts || turnedOn) && films && !allowed(Manifest.permission.CAMERA)) {
                missing.add(Manifest.permission.CAMERA);
            }
            if (activity == null) missing.clear();
            if (!missing.isEmpty()) asking = true;
        }
        MAIN.post(() -> {
            if (!missing.isEmpty()) {
                activity.requestPermissions(missing.toArray(new String[0]), PERMISSION_REQUEST);
            }
            settle();
        });
    }

    /** No call goes on anymore. */
    public static void over() {
        synchronized (Calls.class) {
            name = null;
            tag = null;
            pictures = false;
            muted = false;
            talks = false;
            since = 0;
            warning = null;
            asking = false;
            Calls.class.notifyAll();
        }
        MAIN.post(Calls::settle);
    }

    static synchronized String with() {
        return name;
    }

    static synchronized String notificationTag() {
        return tag;
    }

    static synchronized boolean isMuted() {
        return muted;
    }

    static synchronized boolean talks() {
        return talks;
    }

    static synchronized long since() {
        return since;
    }

    static synchronized String warning() {
        return warning;
    }

    static synchronized boolean films() {
        return pictures;
    }

    static boolean allowed(String permission) {
        Context context = MainActivity.appContext();
        return context != null && context.checkSelfPermission(permission)
                == PackageManager.PERMISSION_GRANTED;
    }

    static synchronized boolean isAsking() {
        return asking;
    }

    /** The user answered whether Caelum may. */
    static void answered() {
        synchronized (Calls.class) {
            asking = false;
            Calls.class.notifyAll();
        }
        // The microphone opens now, or its absence shows.
        CallSound.openAgain();
        settle();
    }

    /** Whether Caelum may, after waiting for the user if they are being asked. */
    static synchronized boolean await(String permission) {
        long until = SystemClock.elapsedRealtime() + ANSWERS_WITHIN;
        while (asking && !allowed(permission)) {
            long left = until - SystemClock.elapsedRealtime();
            if (left <= 0) break;
            try {
                Calls.class.wait(left);
            } catch (InterruptedException e) {
                break;
            }
        }
        return allowed(permission);
    }

    // The rest runs on the main thread.

    /** Null without a call. */
    private static Routes routes;

    /** Has the device be as the call needs it. */
    static void settle() {
        Context context = MainActivity.appContext();
        if (context == null) return;
        boolean goesOn = with() != null;
        if (goesOn && routes == null) {
            routes = new Routes(context);
            routes.start();
        } else if (!goesOn && routes != null) {
            routes.stop();
            routes = null;
        } else if (routes != null) {
            routes.choose();
        }
        ConnectionService.callChanged(context);
        IncomingCallActivity.settle();
        MainActivity activity = MainActivity.current();
        if (activity == null) return;
        // The volume keys are for the call then.
        activity.setVolumeControlStream(goesOn
                ? AudioManager.STREAM_VOICE_CALL : AudioManager.USE_DEFAULT_STREAM_TYPE);
        int awake = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON;
        if (films() || CallScreen.isOn()) activity.getWindow().addFlags(awake);
        else activity.getWindow().clearFlags(awake);
    }

    /** Whether the user can choose the loudspeaker, and whether it is on. */
    static boolean canChoose() {
        return routes != null && routes.choice;
    }

    static boolean isLoud() {
        return routes != null && routes.loud;
    }

    /** The user chose the loudspeaker, or not to use it. */
    public static void setLoudspeaker(boolean on) {
        MAIN.post(() -> {
            if (routes == null) return;
            routes.chosen = on;
            routes.choose();
        });
    }

    /**
     * Whether the user can choose the loudspeaker, and whether the sound
     * comes from it.
     */
    private static native void routed(boolean choice, boolean loud);

    /**
     * Where the sound goes: to a headset if there is one, or else to the ear,
     * or to the loudspeaker while there are pictures to look at.
     */
    private static final class Routes extends AudioDeviceCallback {
        private static final List<Integer> HEADSETS = Arrays.asList(
                26, // TYPE_BLE_HEADSET, from Android 12
                AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
                23, // TYPE_HEARING_AID, from Android 9
                AudioDeviceInfo.TYPE_WIRED_HEADSET,
                AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
                AudioDeviceInfo.TYPE_USB_HEADSET);

        private final AudioManager manager;
        private final AudioFocusRequest focus;
        /** Goes on with the screen off. */
        private final PowerManager.WakeLock awake;
        /** Turns the screen off at the ear; null where nothing tells. */
        private final PowerManager.WakeLock near;
        /** Whether the user wants the loudspeaker; null if they did not say. */
        private Boolean chosen;
        private int modeBefore;
        private boolean choice;
        private boolean loud;

        @SuppressLint("WakelockTimeout")
        Routes(Context context) {
            manager = context.getSystemService(AudioManager.class);
            focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                    .setAudioAttributes(CallSound.SPEECH)
                    .setOnAudioFocusChangeListener(change -> {})
                    .build();
            PowerManager power = context.getSystemService(PowerManager.class);
            awake = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "caelum:call");
            int proximity = PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK;
            near = power.isWakeLockLevelSupported(proximity)
                    ? power.newWakeLock(proximity, "caelum:call-near") : null;
        }

        @SuppressLint("WakelockTimeout")
        void start() {
            // Others stop playing meanwhile.
            manager.requestAudioFocus(focus);
            modeBefore = manager.getMode();
            manager.setMode(AudioManager.MODE_IN_COMMUNICATION);
            awake.acquire();
            // Tells of those there are at once.
            manager.registerAudioDeviceCallback(this, MAIN);
            choose();
        }

        void stop() {
            manager.unregisterAudioDeviceCallback(this);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                manager.clearCommunicationDevice();
            } else {
                bluetooth(false);
                manager.setSpeakerphoneOn(false);
            }
            manager.setMode(modeBefore == AudioManager.MODE_IN_COMMUNICATION
                    ? AudioManager.MODE_NORMAL : modeBefore);
            manager.abandonAudioFocusRequest(focus);
            hold(near, false);
            hold(awake, false);
            routed(false, false);
        }

        @Override public void onAudioDevicesAdded(AudioDeviceInfo[] added) {
            choose();
        }

        @Override public void onAudioDevicesRemoved(AudioDeviceInfo[] removed) {
            choose();
        }

        void choose() {
            List<AudioDeviceInfo> there = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
                    ? manager.getAvailableCommunicationDevices()
                    : Arrays.asList(manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS));
            AudioDeviceInfo headset = null;
            AudioDeviceInfo ear = null;
            AudioDeviceInfo speaker = null;
            for (AudioDeviceInfo device : there) {
                int type = device.getType();
                int rank = HEADSETS.indexOf(type);
                if (rank >= 0 && (headset == null
                        || rank < HEADSETS.indexOf(headset.getType()))) {
                    headset = device;
                } else if (type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE) {
                    ear = device;
                } else if (type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER) {
                    speaker = device;
                }
            }
            AudioDeviceInfo quiet = headset != null ? headset : ear;
            boolean wants = chosen != null ? chosen : headset == null && films();
            loud = speaker != null && (wants || quiet == null);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                AudioDeviceInfo to = loud ? speaker : quiet;
                AudioDeviceInfo now = manager.getCommunicationDevice();
                if (to != null && (now == null || now.getId() != to.getId())
                        && !manager.setCommunicationDevice(to)) {
                    Log.w(BuildConfig.FLAVOR, "a call's sound does not go to " + to.getProductName());
                }
            } else {
                bluetooth(!loud && headset != null
                        && headset.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_SCO);
                manager.setSpeakerphoneOn(loud);
            }
            hold(near, !loud && headset == null && ear != null && !films()
                    && !CallScreen.isOn());
            choice = speaker != null && quiet != null;
            routed(choice, loud);
            IncomingCallActivity.settle();
        }

        /** Before Android 12 a Bluetooth headset has to be asked for calls. */
        @SuppressWarnings("deprecation")
        private void bluetooth(boolean on) {
            if (manager.isBluetoothScoOn() == on) return;
            if (on) manager.startBluetoothSco();
            else manager.stopBluetoothSco();
            manager.setBluetoothScoOn(on);
        }

        @SuppressLint("WakelockTimeout")
        private static void hold(PowerManager.WakeLock lock, boolean on) {
            if (lock == null || lock.isHeld() == on) return;
            if (on) lock.acquire();
            else lock.release();
        }
    }
}
