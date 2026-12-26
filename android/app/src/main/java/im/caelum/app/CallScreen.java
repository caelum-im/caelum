// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.annotation.TargetApi;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.graphics.PixelFormat;
import android.graphics.Point;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.Image;
import android.media.ImageReader;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.Process;
import android.os.SystemClock;
import android.util.Log;
import android.view.Display;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/**
 * The screen, or one app's window, that the user shares in a call. Android
 * asks which, each time anew. The pictures go to the Rust library, and what
 * other apps play.
 */
public final class CallScreen {
    static final int REQUEST = 10;
    private static final String TAG = BuildConfig.FLAVOR;
    /** Calls send no larger pictures. */
    private static final int MOST_PIXELS = 1920 * 1080;
    /** The least time from one picture to the next, in milliseconds. */
    private static final long APART = 66;
    /** Of the sound: samples in a second, and bytes at once, which are 20 ms. */
    private static final int RATE = 48000;
    private static final int PIECE = RATE / 50 * 2;
    /** What the user chose if they chose nothing. */
    private static final String NOTHING = "";

    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    // Under the class's lock.
    private static CallScreen current;
    private static boolean asking;
    private static Intent chosen;
    /** Android lets the app record from now on, or did until just now. */
    private static boolean on;

    private final long id;
    private final MediaProjection projection;
    private final Display display;
    private final DisplayManager displays;
    private final HandlerThread thread = new HandlerThread("caelum-call-screen");
    private final Handler handler;

    // Only on the thread.
    private boolean closed;
    private VirtualDisplay copy;
    private ImageReader reader;
    private int width;
    private int height;
    /** The size of what is shared, where Android tells. */
    private Point told;
    /** The latest picture, until it is passed on. */
    private Image latest;
    private long lastPassed;

    /** What other apps play is passed on. */
    private volatile boolean hears;

    private CallScreen(Context context, long id, MediaProjection projection) {
        this.id = id;
        this.projection = projection;
        displays = context.getSystemService(DisplayManager.class);
        display = displays.getDisplay(Display.DEFAULT_DISPLAY);
        thread.start();
        handler = new Handler(thread.getLooper());
    }

    /** A picture: lines of red, green, blue and nothing, {@code stride} bytes apart. */
    private static native void picture(
            long id, ByteBuffer pixels, int width, int height, int stride);

    /** What other apps play: {@code length} bytes of 16-bit samples, one channel. */
    private static native void sound(long id, ByteBuffer samples, int length);

    /** The user, or Android, ended it. */
    private static native void lost(long id);

    /** Whether a screen is shared. */
    static synchronized boolean isOn() {
        return on;
    }

    /**
     * Has the user choose what to share, and waits for that; null if it is
     * shared from now on, empty if they chose nothing, or what to tell them.
     * The pictures go by the number until {@link #close}.
     */
    public static String open(long id) {
        MainActivity activity = MainActivity.current();
        if (activity == null) return "Open " + BuildConfig.NAME + " to share the screen.";
        MediaProjectionManager manager = activity.getSystemService(MediaProjectionManager.class);
        Intent answer;
        synchronized (CallScreen.class) {
            // Asked twice: the first question still shows.
            if (asking) return NOTHING;
            asking = true;
            chosen = null;
            MAIN.post(() -> ask(activity, manager));
            try {
                while (asking && MainActivity.current() == activity) {
                    CallScreen.class.wait(1000);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            asking = false;
            answer = chosen;
            chosen = null;
            if (answer == null) return NOTHING;
            on = true;
        }
        // Android 14+ wants a service that says what it does first.
        String[] problem = {null};
        Object done = new Object();
        boolean[] over = {false};
        MAIN.post(() -> {
            problem[0] = share(activity, manager, answer, id);
            synchronized (done) {
                over[0] = true;
                done.notifyAll();
            }
        });
        synchronized (done) {
            try {
                while (!over[0]) done.wait();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
        if (problem[0] != null) turnedOff();
        return problem[0];
    }

    private static void ask(Activity activity, MediaProjectionManager manager) {
        try {
            activity.startActivityForResult(manager.createScreenCaptureIntent(), REQUEST);
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot ask for the screen", e);
            answered(Activity.RESULT_CANCELED, null);
        }
    }

    /** The user chose, or did not. */
    static synchronized void answered(int result, Intent data) {
        chosen = result == Activity.RESULT_OK ? data : null;
        asking = false;
        CallScreen.class.notifyAll();
    }

    private static String share(
            Context context, MediaProjectionManager manager, Intent answer, long id) {
        try {
            Calls.settle();
            MediaProjection projection =
                    manager.getMediaProjection(Activity.RESULT_OK, answer);
            if (projection == null) return "Android does not let " + BuildConfig.NAME + " share the screen.";
            CallScreen screen = new CallScreen(context, id, projection);
            synchronized (CallScreen.class) {
                current = screen;
            }
            projection.registerCallback(screen.follow, screen.handler);
            screen.handler.post(screen::start);
            return null;
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot share the screen", e);
            return "Android does not let " + BuildConfig.NAME + " share the screen.";
        }
    }

    /**
     * Has what other apps play passed on too, for as long as the screen is
     * shared. Returns why not, or null. Apps can keep theirs to themselves,
     * and Android leaves calls out.
     */
    public static String listen(long id) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return "Android is too old.";
        CallScreen screen;
        synchronized (CallScreen.class) {
            if (current == null || current.id != id) return "The screen is not shared.";
            screen = current;
        }
        try {
            screen.hear();
            return null;
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot record what plays", e);
            return "Android does not let " + BuildConfig.NAME + ".";
        }
    }

    @TargetApi(Build.VERSION_CODES.Q)
    @SuppressWarnings("MissingPermission")
    private void hear() {
        AudioPlaybackCaptureConfiguration what =
                new AudioPlaybackCaptureConfiguration.Builder(projection)
                        .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                        .addMatchingUsage(AudioAttributes.USAGE_GAME)
                        .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                        // The others are not to hear themselves.
                        .excludeUid(Process.myUid())
                        .build();
        AudioFormat format = new AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(RATE)
                .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                .build();
        int least = AudioRecord.getMinBufferSize(
                RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord record = new AudioRecord.Builder()
                .setAudioFormat(format)
                .setBufferSizeInBytes(Math.max(least, PIECE * 4))
                .setAudioPlaybackCaptureConfig(what)
                .build();
        hears = true;
        new Thread(() -> passOn(record), "caelum-screen-sound").start();
    }

    private void passOn(AudioRecord record) {
        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO);
        ByteBuffer piece = ByteBuffer.allocateDirect(PIECE).order(ByteOrder.nativeOrder());
        try {
            record.startRecording();
            while (hears) {
                int length = record.read(piece, PIECE);
                if (length < 0) {
                    Log.w(TAG, "what plays is no longer recorded: " + length);
                    break;
                }
                sound(id, piece, length);
            }
            record.stop();
        } catch (IllegalStateException e) {
            Log.w(TAG, "cannot record what plays", e);
        } finally {
            record.release();
        }
    }

    public static void close(long id) {
        synchronized (CallScreen.class) {
            if (current == null || current.id != id) return;
            CallScreen screen = current;
            current = null;
            screen.hears = false;
            screen.handler.post(screen::stop);
        }
        turnedOff();
    }

    /** Has the service no longer say that it records the screen. */
    private static void turnedOff() {
        synchronized (CallScreen.class) {
            on = false;
        }
        MAIN.post(Calls::settle);
    }

    private final MediaProjection.Callback follow = new MediaProjection.Callback() {
        @Override public void onStop() {
            if (!closed) lost(id);
        }

        // From Android 14: of the one app that is shared.
        @Override public void onCapturedContentResize(int width, int height) {
            told = new Point(width, height);
            fit();
        }
    };

    private final DisplayManager.DisplayListener turned = new DisplayManager.DisplayListener() {
        @Override public void onDisplayAdded(int display) {}

        @Override public void onDisplayRemoved(int display) {}

        @Override public void onDisplayChanged(int display) {
            if (display == Display.DEFAULT_DISPLAY) fit();
        }
    };

    private void start() {
        if (closed) return;
        try {
            displays.registerDisplayListener(turned, handler);
            fit();
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot share the screen", e);
            lost(id);
        }
    }

    /** Has the pictures be as large as what is shared, or as calls send. */
    @SuppressWarnings("deprecation")
    private void fit() {
        if (closed) return;
        Point size = new Point();
        if (told != null && told.x > 0 && told.y > 0) size.set(told.x, told.y);
        else display.getRealSize(size);
        double by = Math.min(1, Math.sqrt((double) MOST_PIXELS / ((double) size.x * size.y)));
        int wide = Math.max(2, (int) Math.round(size.x * by / 2) * 2);
        int high = Math.max(2, (int) Math.round(size.y * by / 2) * 2);
        if (copy != null && wide == width && high == height) return;
        width = wide;
        height = high;
        ImageReader before = reader;
        reader = ImageReader.newInstance(wide, high, PixelFormat.RGBA_8888, 4);
        reader.setOnImageAvailableListener(this::take, handler);
        if (copy == null) {
            copy = projection.createVirtualDisplay(BuildConfig.NAME, wide, high, 160,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    reader.getSurface(), null, handler);
        } else {
            // There may be only one of them for each time the user is asked.
            // The surface first: Android places the picture as it resizes,
            // by the size of the surface it has then.
            copy.setSurface(reader.getSurface());
            copy.resize(wide, high, 160);
        }
        forget();
        if (before != null) before.close();
    }

    /**
     * Notes the latest picture, which goes out once the last is long enough
     * ago: the last before the screen stands still is not to be lost.
     */
    private void take(ImageReader images) {
        if (closed || images != reader) return;
        Image image;
        try {
            image = images.acquireLatestImage();
        } catch (IllegalStateException e) {
            return;
        }
        if (image == null) return;
        boolean waits = latest != null;
        forget();
        latest = image;
        if (waits) return;
        long since = SystemClock.uptimeMillis() - lastPassed;
        handler.postDelayed(this::pass, Math.max(0, APART - since));
    }

    private void pass() {
        if (closed || latest == null) return;
        lastPassed = SystemClock.uptimeMillis();
        Image.Plane plane = latest.getPlanes()[0];
        if (plane.getPixelStride() == 4) {
            picture(id, plane.getBuffer(), latest.getWidth(), latest.getHeight(),
                    plane.getRowStride());
        }
        forget();
    }

    private void forget() {
        if (latest != null) latest.close();
        latest = null;
    }

    private void stop() {
        closed = true;
        displays.unregisterDisplayListener(turned);
        forget();
        if (copy != null) copy.release();
        if (reader != null) reader.close();
        projection.unregisterCallback(follow);
        projection.stop();
        thread.quitSafely();
    }
}
