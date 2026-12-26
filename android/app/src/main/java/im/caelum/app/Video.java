// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.app.Activity;
import android.graphics.SurfaceTexture;
import android.media.AudioAttributes;
import android.media.MediaDataSource;
import android.media.MediaPlayer;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.view.Surface;
import android.view.WindowManager;

import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;

/**
 * Plays a video for the Rust library through Android's own media player,
 * with the device's decoders. GPUI draws the window and cannot show a
 * Surface in it, so the pictures go to a texture, are shrunk to the size
 * they show in by the GPU on a thread of their own, and are read back.
 *
 * Made and called from the Rust UI thread; the player's listeners run on
 * the main thread.
 */
public final class Video {
    /** The longest side of a picture read back. */
    private static final int LARGEST = 2560;
    /** Bytes before the pixels in a picture's buffer: width and height. */
    private static final int HEADER = 8;

    private final MediaPlayer player = new MediaPlayer();
    private final Pictures pictures;

    // Guarded by `this`.
    private boolean prepared;
    private boolean playing = true;
    private boolean finished;
    private boolean seeking;
    /** Where to seek to after the seek under way, or -1. */
    private long next = -1;
    private long position;
    private boolean muted;
    private boolean failed;
    private boolean released;
    /** It ran into what is still downloading. */
    private boolean stalled;

    /** What it plays from while that downloads, else null. */
    private final Arriving arriving;

    /** Opens the file and plays it. What goes wrong shows in the status. */
    public Video(String path) {
        this(path, null);
    }

    /**
     * Plays a file still downloading, which the Rust library knows by this
     * number.
     */
    public Video(long file) {
        this(null, new Arriving(file));
    }

    private Video(String path, Arriving arriving) {
        this.arriving = arriving;
        pictures = new Pictures();
        player.setOnPreparedListener(p -> onPrepared());
        player.setOnVideoSizeChangedListener((p, w, h) -> pictures.resize(w, h));
        player.setOnSeekCompleteListener(p -> onSought());
        player.setOnCompletionListener(p -> onFinished());
        player.setOnInfoListener((p, what, extra) -> {
            if (what == MediaPlayer.MEDIA_INFO_VIDEO_NOT_PLAYING) fail("no decoder", null);
            if (what == MediaPlayer.MEDIA_INFO_BUFFERING_START) stall(true);
            if (what == MediaPlayer.MEDIA_INFO_BUFFERING_END) stall(false);
            return false;
        });
        player.setOnErrorListener((p, what, extra) -> {
            fail("error " + what + ", " + extra, null);
            return true;
        });
        pictures.start(surface -> {
            synchronized (this) {
                if (released) return;
                try {
                    player.setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                            .build());
                    if (arriving != null) {
                        player.setDataSource(arriving);
                    } else {
                        player.setDataSource(path);
                    }
                    player.setSurface(surface);
                    player.prepareAsync();
                } catch (IOException | RuntimeException e) {
                    fail("cannot open the file", e);
                }
            }
        }, e -> fail("no OpenGL", e));
    }

    private synchronized void fail(String why, Exception e) {
        Log.w(BuildConfig.FLAVOR, "video: " + why, e);
        failed = true;
        playing = false;
        keepScreenOn(false);
    }

    private synchronized void stall(boolean on) {
        stalled = on;
    }

    private synchronized void onPrepared() {
        if (released) return;
        boolean pictured = false;
        try {
            for (MediaPlayer.TrackInfo track : player.getTrackInfo()) {
                pictured |= track.getTrackType()
                        == MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_VIDEO;
            }
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "video", e);
        }
        if (!pictured) {
            fail("no pictures", null);
            return;
        }
        prepared = true;
        float volume = muted ? 0 : 1;
        player.setVolume(volume, volume);
        if (next >= 0) {
            long to = next;
            next = -1;
            seek(to);
        }
        if (playing) {
            player.start();
            keepScreenOn(true);
        }
    }

    private synchronized void onSought() {
        if (released) return;
        seeking = false;
        if (next >= 0) {
            long to = next;
            next = -1;
            seek(to);
        }
    }

    private synchronized void onFinished() {
        // A seek may have come before the news of the end.
        if (released || failed || seeking) return;
        finished = true;
        playing = false;
        keepScreenOn(false);
    }

    public synchronized void play() {
        if (released || failed) return;
        playing = true;
        if (!prepared) return;
        if (finished) seek(0);
        player.start();
        keepScreenOn(true);
    }

    public synchronized void pause() {
        if (released) return;
        playing = false;
        if (!prepared) return;
        try {
            if (player.isPlaying()) player.pause();
        } catch (IllegalStateException e) {
            // It failed, and does not play either.
            Log.w(BuildConfig.FLAVOR, "video", e);
        }
        keepScreenOn(false);
    }

    public synchronized void seek(long to) {
        if (released || failed) return;
        position = to;
        finished = false;
        if (!prepared || seeking) {
            next = to;
            return;
        }
        seeking = true;
        player.seekTo(to, MediaPlayer.SEEK_CLOSEST);
    }

    public synchronized void setMuted(boolean on) {
        if (released) return;
        muted = on;
        float volume = on ? 0 : 1;
        if (prepared) player.setVolume(volume, volume);
    }

    /**
     * Position and duration in milliseconds (the duration -1 when unknown),
     * then 1 or 0 each: whether it plays or will, whether it is loading,
     * whether it finished, whether it is muted, whether it failed; and the
     * width and height, 0 until known.
     */
    public synchronized long[] status() {
        long duration = -1;
        if (prepared && !failed && !released) {
            duration = player.getDuration();
            if (!seeking) position = player.getCurrentPosition();
            if (finished && duration > 0) position = duration;
        }
        return new long[] {
            position, duration, playing ? 1 : 0, !prepared || seeking || stalled ? 1 : 0,
            finished ? 1 : 0, muted ? 1 : 0, failed ? 1 : 0,
            pictures.width, pictures.height,
        };
    }

    /**
     * The picture to show now if it is a new one, else null: its width and
     * height as two ints in the device's byte order, then its pixels as
     * blue, green, red and alpha from the top. The buffer stays as it is
     * until the next one is asked for. The picture shows in a space of
     * `width` by `height` pixels.
     */
    public ByteBuffer frame(int width, int height) {
        return pictures.take(width, height);
    }

    public synchronized void release() {
        if (released) return;
        released = true;
        keepScreenOn(false);
        // First, as the player waits for what it reads.
        if (arriving != null) arriving.close();
        player.release();
        pictures.quit();
    }

    /** Reads a file still downloading, waiting for what is not here yet. */
    private static final class Arriving extends MediaDataSource {
        private final long file;

        Arriving(long file) {
            this.file = file;
        }

        @Override
        public int readAt(long position, byte[] buffer, int offset, int size)
                throws IOException {
            if (size == 0) return 0;
            int read = readArriving(file, position, buffer, offset, size);
            if (read == -2) throw new IOException("the download failed");
            return read;
        }

        @Override
        public long getSize() {
            return sizeOfArriving(file);
        }

        @Override
        public void close() {
            closeArriving(file);
        }
    }

    /**
     * Reads at most `size` bytes at `position`, as soon as one is there.
     * Returns how many, -1 at the end, and -2 when they will not come.
     */
    private static native int readArriving(long file, long position, byte[] buffer, int offset,
            int size);

    /** How large the file will be, or -1 when that is not known. */
    private static native long sizeOfArriving(long file);

    /** Ends reads under way, and lets go of the file. */
    private static native void closeArriving(long file);

    private static void keepScreenOn(boolean on) {
        Activity activity = MainActivity.current();
        if (activity == null) return;
        activity.runOnUiThread(() -> {
            if (on) {
                activity.getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                activity.getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        });
    }

    private interface Ready {
        void surface(Surface surface);
    }

    private interface Failed {
        void because(RuntimeException e);
    }

    /** Draws the player's pictures at the size wanted, and reads them. */
    private static final class Pictures {
        private static final String VERTEX =
                "attribute vec2 at;\n"
                + "uniform mat4 turn;\n"
                + "varying vec2 from;\n"
                + "void main() {\n"
                // The row read first is the lowest one drawn: the picture's
                // top, where the texture's coordinates are 1.
                + "  from = (turn * vec4(at.x, 1.0 - at.y, 0.0, 1.0)).xy;\n"
                + "  gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);\n"
                + "}\n";
        private static final String FRAGMENT =
                "#extension GL_OES_EGL_image_external : require\n"
                + "precision mediump float;\n"
                + "uniform samplerExternalOES picture;\n"
                + "varying vec2 from;\n"
                + "void main() {\n"
                + "  gl_FragColor = vec4(texture2D(picture, from).bgr, 1.0);\n"
                + "}\n";

        private final HandlerThread thread = new HandlerThread("caelum-video");
        private Handler handler;

        /** The video's size, upright. */
        volatile int width;
        volatile int height;

        // Guarded by `this`.
        private int fitWidth = LARGEST;
        private int fitHeight = LARGEST;
        /** A picture not yet taken. */
        private ByteBuffer ready;
        /** One to read the next picture into. */
        private ByteBuffer spare;
        /** The one last taken, which the window may still read. */
        private ByteBuffer taken;

        // The rest is the thread's own.
        private EGLDisplay display = EGL14.EGL_NO_DISPLAY;
        private EGLContext context = EGL14.EGL_NO_CONTEXT;
        private EGLSurface nowhere = EGL14.EGL_NO_SURFACE;
        private SurfaceTexture texture;
        private Surface surface;
        private int turn;
        private int target;
        private int targetWidth;
        private int targetHeight;
        private boolean pictured;

        void start(Ready then, Failed otherwise) {
            thread.start();
            handler = new Handler(thread.getLooper());
            handler.post(() -> {
                try {
                    setUp();
                } catch (RuntimeException e) {
                    otherwise.because(e);
                    return;
                }
                then.surface(surface);
            });
        }

        void resize(int w, int h) {
            width = w;
            height = h;
        }

        synchronized ByteBuffer take(int w, int h) {
            // Zoomed in while paused, it is drawn again, sharper.
            boolean larger = w > fitWidth + fitWidth / 4;
            fitWidth = w;
            fitHeight = h;
            if (larger) handler.post(this::draw);
            if (ready == null) return null;
            if (taken != null) spare = taken;
            taken = ready;
            ready = null;
            return taken;
        }

        void quit() {
            handler.post(() -> {
                if (surface != null) surface.release();
                if (texture != null) texture.release();
                if (display != EGL14.EGL_NO_DISPLAY) {
                    EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE,
                            EGL14.EGL_NO_CONTEXT);
                    EGL14.eglDestroySurface(display, nowhere);
                    EGL14.eglDestroyContext(display, context);
                    // Not eglTerminate: GPUI draws with this display too.
                    EGL14.eglReleaseThread();
                }
                thread.quit();
            });
        }

        private void setUp() {
            display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
            int[] version = new int[2];
            check(EGL14.eglInitialize(display, version, 0, version, 1), "display");
            EGLConfig[] configs = new EGLConfig[1];
            int[] count = new int[1];
            check(EGL14.eglChooseConfig(display, new int[] {
                EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT,
                EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
                EGL14.EGL_NONE,
            }, 0, configs, 0, 1, count, 0) && count[0] > 0, "configuration");
            context = EGL14.eglCreateContext(display, configs[0], EGL14.EGL_NO_CONTEXT,
                    new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
            check(context != EGL14.EGL_NO_CONTEXT, "context");
            nowhere = EGL14.eglCreatePbufferSurface(display, configs[0],
                    new int[] {EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE}, 0);
            check(EGL14.eglMakeCurrent(display, nowhere, nowhere, context), "surface");

            int program = GLES20.glCreateProgram();
            GLES20.glAttachShader(program, shader(GLES20.GL_VERTEX_SHADER, VERTEX));
            GLES20.glAttachShader(program, shader(GLES20.GL_FRAGMENT_SHADER, FRAGMENT));
            GLES20.glBindAttribLocation(program, 0, "at");
            GLES20.glLinkProgram(program);
            int[] linked = new int[1];
            GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, linked, 0);
            check(linked[0] != 0, "program: " + GLES20.glGetProgramInfoLog(program));
            GLES20.glUseProgram(program);
            turn = GLES20.glGetUniformLocation(program, "turn");
            FloatBuffer corners = ByteBuffer.allocateDirect(8 * 4)
                    .order(ByteOrder.nativeOrder()).asFloatBuffer();
            corners.put(new float[] {0, 0, 1, 0, 0, 1, 1, 1}).position(0);
            GLES20.glEnableVertexAttribArray(0);
            GLES20.glVertexAttribPointer(0, 2, GLES20.GL_FLOAT, false, 0, corners);
            this.corners = corners;

            int[] names = new int[3];
            GLES20.glGenTextures(2, names, 0);
            GLES20.glGenFramebuffers(1, names, 2);
            target = names[1];
            GLES20.glBindTexture(GLES20.GL_TEXTURE_2D, target);
            GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, names[2]);
            int external = GLES11Ext.GL_TEXTURE_EXTERNAL_OES;
            GLES20.glBindTexture(external, names[0]);
            GLES20.glTexParameteri(external, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR);
            GLES20.glTexParameteri(external, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR);
            GLES20.glTexParameteri(external, GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_CLAMP_TO_EDGE);
            GLES20.glTexParameteri(external, GLES20.GL_TEXTURE_WRAP_T, GLES20.GL_CLAMP_TO_EDGE);
            texture = new SurfaceTexture(names[0]);
            texture.setOnFrameAvailableListener(t -> {
                t.updateTexImage();
                pictured = true;
                draw();
            }, handler);
            surface = new Surface(texture);
        }

        /** Kept because OpenGL reads it on every draw. */
        private FloatBuffer corners;

        private void draw() {
            int w = width;
            int h = height;
            if (!pictured || w <= 0 || h <= 0) return;
            ByteBuffer pixels;
            synchronized (this) {
                float by = Math.max(1, Math.max((float) w / Math.max(fitWidth, 1),
                        (float) h / Math.max(fitHeight, 1)));
                by = Math.max(by, (float) Math.max(w, h) / LARGEST);
                w = Math.max(1, Math.round(w / by));
                h = Math.max(1, Math.round(h / by));
                // One not taken in time makes way.
                pixels = ready != null ? ready : spare;
                ready = null;
                spare = null;
            }
            int size = HEADER + w * h * 4;
            if (pixels == null || pixels.capacity() < size) {
                pixels = ByteBuffer.allocateDirect(size).order(ByteOrder.nativeOrder());
            }
            if (w != targetWidth || h != targetHeight) {
                GLES20.glBindTexture(GLES20.GL_TEXTURE_2D, target);
                GLES20.glTexImage2D(GLES20.GL_TEXTURE_2D, 0, GLES20.GL_RGBA, w, h, 0,
                        GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, null);
                GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_MIN_FILTER,
                        GLES20.GL_LINEAR);
                GLES20.glFramebufferTexture2D(GLES20.GL_FRAMEBUFFER,
                        GLES20.GL_COLOR_ATTACHMENT0, GLES20.GL_TEXTURE_2D, target, 0);
                targetWidth = w;
                targetHeight = h;
            }
            float[] matrix = new float[16];
            texture.getTransformMatrix(matrix);
            GLES20.glUniformMatrix4fv(turn, 1, false, matrix, 0);
            GLES20.glViewport(0, 0, w, h);
            GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);
            pixels.clear();
            pixels.putInt(w).putInt(h);
            GLES20.glReadPixels(0, 0, w, h, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, pixels);
            synchronized (this) {
                ready = pixels;
            }
        }

        private static int shader(int kind, String source) {
            int shader = GLES20.glCreateShader(kind);
            GLES20.glShaderSource(shader, source);
            GLES20.glCompileShader(shader);
            int[] compiled = new int[1];
            GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, compiled, 0);
            check(compiled[0] != 0, "shader: " + GLES20.glGetShaderInfoLog(shader));
            return shader;
        }

        private static void check(boolean good, String what) {
            if (!good) throw new IllegalStateException(what);
        }
    }
}
