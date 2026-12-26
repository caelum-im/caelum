// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.annotation.SuppressLint;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.media.audiofx.AcousticEchoCanceler;
import android.media.audiofx.AutomaticGainControl;
import android.media.audiofx.NoiseSuppressor;
import android.os.Process;
import android.util.Log;

import java.nio.ByteBuffer;
import java.util.HashMap;
import java.util.Map;

/**
 * The microphone and the speakers of a call, on a thread each, which hand
 * the Rust library 10 ms at a time. Called from the call's sound thread.
 */
public final class CallSound {
    static final AudioAttributes SPEECH = new AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
            .build();
    /** As caelum-call has it. */
    private static final int RATE = 48_000;
    /** The samples of 10 ms, and their bytes. */
    private static final int PIECE = RATE / 100;
    private static final int BYTES = PIECE * 2;

    /** Those open, by the numbers the Rust library gave them. */
    private static final Map<Long, CallSound> OPEN = new HashMap<>();

    private final long id;
    private volatile boolean closed;

    private CallSound(long id) {
        this.id = id;
    }

    /** The microphone heard this many samples. */
    private static native void heard(long id, ByteBuffer samples, int count);

    /** Fills in this many samples to play. */
    private static native void play(long id, ByteBuffer samples, int count);

    /** One of them stopped working. */
    private static native void failed(long id);

    /** Whether the device takes the others' voices out of the user's. */
    public static boolean cancelsEcho() {
        return AcousticEchoCanceler.isAvailable();
    }

    /** Opens both; null, or what does not work, for the user. */
    public static String open(long id) {
        CallSound sound = new CallSound(id);
        synchronized (OPEN) {
            OPEN.put(id, sound);
        }
        boolean plays = sound.startPlaying();
        String unheard = null;
        if (Calls.allowed(Manifest.permission.RECORD_AUDIO)) {
            if (!sound.startListening()) {
                unheard = BuildConfig.NAME + " cannot use the microphone, so the others do not hear you.";
            }
        } else if (!Calls.isAsking()) {
            unheard = BuildConfig.NAME + " is not allowed to use the microphone, so the others do not hear "
                    + "you. You can allow that in Android's settings for the app.";
        }
        if (plays) return unheard;
        return unheard == null ? BuildConfig.NAME + " cannot play sound, so you do not hear the others."
                : BuildConfig.NAME + " can use neither the microphone nor the speakers.";
    }

    public static void close(long id) {
        CallSound sound;
        synchronized (OPEN) {
            sound = OPEN.remove(id);
        }
        // Its threads see that within one piece, and close what they have.
        if (sound != null) sound.closed = true;
    }

    /** Has the Rust library close and open them again. */
    static void openAgain() {
        synchronized (OPEN) {
            for (long id : OPEN.keySet()) failed(id);
        }
    }

    private void fails(String what) {
        Log.w(BuildConfig.FLAVOR, "a call's " + what);
        if (!closed) failed(id);
    }

    private boolean startPlaying() {
        int least = AudioTrack.getMinBufferSize(
                RATE, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioTrack track;
        try {
            track = new AudioTrack.Builder()
                    .setAudioAttributes(SPEECH)
                    .setAudioFormat(new AudioFormat.Builder()
                            .setSampleRate(RATE)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .build())
                    .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                    .setBufferSizeInBytes(Math.max(least, 2 * BYTES))
                    .build();
            track.play();
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "a call plays no sound", e);
            return false;
        }
        start("caelum-call-play", () -> {
            ByteBuffer piece = ByteBuffer.allocateDirect(BYTES);
            while (!closed) {
                play(id, piece, PIECE);
                piece.clear();
                int written = track.write(piece, BYTES, AudioTrack.WRITE_BLOCKING);
                if (written < 0) {
                    fails("sound stopped: " + written);
                    break;
                }
            }
            track.release();
        });
        return true;
    }

    /** Only once the user allowed it. */
    @SuppressLint("MissingPermission")
    private boolean startListening() {
        int least = AudioRecord.getMinBufferSize(
                RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        AudioRecord record;
        try {
            // Without echo, noise and uneven loudness, as far as the device can.
            record = new AudioRecord(MediaRecorder.AudioSource.VOICE_COMMUNICATION, RATE,
                    AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT,
                    Math.max(least, 4 * BYTES));
        } catch (RuntimeException e) {
            Log.w(BuildConfig.FLAVOR, "a call has no microphone", e);
            return false;
        }
        if (record.getState() != AudioRecord.STATE_INITIALIZED) {
            Log.w(BuildConfig.FLAVOR, "a call has no microphone");
            record.release();
            return false;
        }
        int session = record.getAudioSessionId();
        AcousticEchoCanceler echo =
                AcousticEchoCanceler.isAvailable() ? AcousticEchoCanceler.create(session) : null;
        if (echo != null) echo.setEnabled(true);
        NoiseSuppressor noise =
                NoiseSuppressor.isAvailable() ? NoiseSuppressor.create(session) : null;
        if (noise != null) noise.setEnabled(true);
        AutomaticGainControl gain =
                AutomaticGainControl.isAvailable() ? AutomaticGainControl.create(session) : null;
        if (gain != null) gain.setEnabled(true);
        try {
            record.startRecording();
        } catch (IllegalStateException e) {
            Log.w(BuildConfig.FLAVOR, "a call has no microphone", e);
            record.release();
            return false;
        }
        start("caelum-call-hear", () -> {
            ByteBuffer piece = ByteBuffer.allocateDirect(BYTES);
            while (!closed) {
                piece.clear();
                int read = record.read(piece, BYTES, AudioRecord.READ_BLOCKING);
                if (read < 0) {
                    fails("microphone stopped: " + read);
                    break;
                }
                heard(id, piece, read / 2);
            }
            if (echo != null) echo.release();
            if (noise != null) noise.release();
            if (gain != null) gain.release();
            record.release();
        });
        return true;
    }

    private static void start(String name, Runnable work) {
        new Thread(() -> {
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
            work.run();
        }, name).start();
    }
}
