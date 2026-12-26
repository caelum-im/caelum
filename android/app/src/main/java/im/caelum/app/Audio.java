// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.media.AudioAttributes;
import android.media.MediaPlayer;
import android.media.MediaRecorder;
import android.os.Build;
import android.os.SystemClock;
import android.util.Log;

import java.io.File;
import java.io.IOException;

/**
 * Plays audio attachments and records voice messages for the Rust library,
 * through Android's own media player and recorder: they play what chat
 * clients send (Opus, AAC, MP3) without codecs in the app. One file plays
 * and one recording runs at a time. Called from the Rust UI thread.
 */
public final class Audio {
    private static final int PERMISSION_REQUEST = 7;

    private static MediaPlayer player;
    private static boolean finished;
    private static MediaRecorder recorder;
    private static String recordingPath;
    private static long recordingStarted;

    private Audio() {}

    /** Plays the file from its start; null, or what went wrong. */
    public static synchronized String play(String path) {
        stop();
        MediaPlayer next = new MediaPlayer();
        try {
            next.setAudioAttributes(new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build());
            next.setDataSource(path);
            next.prepare();
        } catch (IOException | RuntimeException e) {
            next.release();
            Log.w(BuildConfig.FLAVOR, "cannot play " + path, e);
            return "this file does not play here";
        }
        next.setOnCompletionListener(done -> {
            synchronized (Audio.class) {
                if (done == player) finished = true;
            }
        });
        finished = false;
        next.start();
        player = next;
        return null;
    }

    public static synchronized void pause() {
        if (player != null && player.isPlaying()) player.pause();
    }

    public static synchronized void resume() {
        if (player == null) return;
        if (finished) {
            player.seekTo(0);
            finished = false;
        }
        player.start();
    }

    public static synchronized void stop() {
        if (player != null) {
            player.release();
            player = null;
        }
    }

    public static synchronized void seek(int positionMs) {
        if (player == null) return;
        player.seekTo(positionMs);
        finished = false;
    }

    /**
     * Where playback stands: position and duration in milliseconds (the
     * duration -1 when unknown), whether it plays, and whether it played to
     * the end; or null when nothing plays.
     */
    public static synchronized long[] status() {
        if (player == null) return null;
        int duration = player.getDuration();
        long position = finished && duration > 0 ? duration : player.getCurrentPosition();
        return new long[] {
            position, duration, player.isPlaying() ? 1 : 0, finished ? 1 : 0
        };
    }

    /** Ogg Opus where Android records it (10 and later), else AAC. */
    private static boolean opus() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q;
    }

    public static String recordingExtension() {
        return opus() ? "ogg" : "m4a";
    }

    /**
     * Starts recording into the file; null, or what to tell the user. The
     * first time, it asks for the microphone instead.
     */
    public static synchronized String startRecording(String path) {
        cancelRecording();
        Context context = MainActivity.appContext();
        if (context == null) return "Could not record: the app is not ready";
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED) {
            Activity activity = MainActivity.current();
            if (activity != null) {
                activity.runOnUiThread(() -> activity.requestPermissions(
                        new String[] {Manifest.permission.RECORD_AUDIO}, PERMISSION_REQUEST));
            }
            return "Allow " + BuildConfig.NAME + " to use the microphone, then tap the microphone again.";
        }
        MediaRecorder next = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
                ? new MediaRecorder(context)
                : new MediaRecorder();
        try {
            next.setAudioSource(MediaRecorder.AudioSource.MIC);
            if (opus()) {
                next.setOutputFormat(MediaRecorder.OutputFormat.OGG);
                next.setAudioEncoder(MediaRecorder.AudioEncoder.OPUS);
                next.setAudioSamplingRate(48000);
                next.setAudioEncodingBitRate(32000);
            } else {
                next.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
                next.setAudioEncoder(MediaRecorder.AudioEncoder.AAC);
                next.setAudioSamplingRate(44100);
                next.setAudioEncodingBitRate(64000);
            }
            next.setAudioChannels(1);
            next.setOutputFile(path);
            next.prepare();
            next.start();
        } catch (IOException | RuntimeException e) {
            next.release();
            new File(path).delete();
            Log.w(BuildConfig.FLAVOR, "cannot record", e);
            return "Could not record: the microphone is not available";
        }
        recorder = next;
        recordingPath = path;
        recordingStarted = SystemClock.elapsedRealtime();
        return null;
    }

    /** The loudest the microphone was since this was last asked, 0 to 1. */
    public static synchronized float level() {
        if (recorder == null) return 0;
        return recorder.getMaxAmplitude() / 32767f;
    }

    /** Ends the recording: its length in milliseconds, or -1 if it failed. */
    public static synchronized long finishRecording() {
        if (recorder == null) return -1;
        long length = SystemClock.elapsedRealtime() - recordingStarted;
        try {
            recorder.stop();
        } catch (RuntimeException e) {
            // Stopping at once, before any audio, fails.
            Log.w(BuildConfig.FLAVOR, "the recording failed", e);
            length = -1;
        }
        recorder.release();
        recorder = null;
        if (length < 0) new File(recordingPath).delete();
        return length;
    }

    /** Ends the recording and deletes it. */
    public static synchronized void cancelRecording() {
        if (recorder == null) return;
        try {
            recorder.stop();
        } catch (RuntimeException e) {
            // Nothing recorded yet.
        }
        recorder.release();
        recorder = null;
        new File(recordingPath).delete();
    }
}
