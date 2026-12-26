// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.Manifest;
import android.app.Activity;
import android.app.KeyguardManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.Chronometer;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.lang.ref.WeakReference;

/**
 * Someone calls while the device is locked: who, and whether to answer. It
 * shows over the lock screen in place of the app, whose chats nobody is to
 * see there. The user talks without unlocking, and this then shows the call
 * until it is over or they open the app. The app has the call: if it does not
 * run, it starts behind the lock screen.
 */
public final class IncomingCallActivity extends Activity {
    private static final String EXTRA_NAME = "name";
    private static final String EXTRA_KIND = "kind";
    private static final String EXTRA_PICTURE = "picture";

    /** How long a call may take to go on once the user took it, in milliseconds. */
    private static final long GOES_ON_WITHIN = 25_000;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    private static WeakReference<IncomingCallActivity> current = new WeakReference<>(null);

    // The rest runs on the main thread.

    /** What this showed for the call that the user took here; null without one. */
    private static Intent taken;
    /** That call goes on. */
    private static boolean began;
    private static final Runnable GIVE_UP = () -> {
        if (!began) ended();
    };

    private String tag;
    /** What changes during a call; null while it rings. */
    private TextView state;
    private Chronometer time;
    private TextView warning;
    private Button mute;
    private Button loudspeaker;

    static Intent intent(Context context, String tag, String name, String kind, byte[] picture) {
        return new Intent(context, IncomingCallActivity.class)
                .putExtra(Notifications.EXTRA_TAG, tag)
                .putExtra(EXTRA_NAME, name)
                .putExtra(EXTRA_KIND, kind)
                .putExtra(EXTRA_PICTURE, picture)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_NO_USER_ACTION);
    }

    /** The call under the tag no longer rings. */
    static void over(String tag) {
        IncomingCallActivity activity = current.get();
        if (activity == null) return;
        activity.runOnUiThread(() -> {
            if (tag.equals(activity.tag) && !isTaken(tag)) activity.leave();
        });
    }

    private static boolean isTaken(String tag) {
        return taken != null && tag != null
                && tag.equals(taken.getStringExtra(Notifications.EXTRA_TAG));
    }

    /** The app started behind the lock screen, for the call that was taken here. */
    static void appStarted(MainActivity app, String tag) {
        if (!isTaken(tag)) return;
        nativeTake(tag);
        // The app is above this now, and the lock screen shows instead of it.
        app.startActivity(new Intent(taken));
    }

    /** The call the user is in changed, or is over. */
    static void settle() {
        if (taken == null) return;
        if (isTaken(Calls.notificationTag())) {
            began = true;
            IncomingCallActivity activity = current.get();
            if (activity != null && activity.state != null) activity.showChanges();
        } else if (began) {
            ended();
        }
    }

    private static void ended() {
        MAIN.removeCallbacks(GIVE_UP);
        IncomingCallActivity activity = current.get();
        boolean shows = activity != null && isTaken(activity.tag);
        taken = null;
        if (shows) activity.finish();
    }

    /** Goes back to the call that was taken here, if there is one. */
    private void leave() {
        if (taken == null) finish();
        else show(new Intent(taken));
    }

    @SuppressWarnings("deprecation")
    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            setShowWhenLocked(true);
            setTurnScreenOn(true);
        } else {
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED
                    | WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON);
        }
        current = new WeakReference<>(this);
        show(getIntent());
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        show(intent);
    }

    private int dp(int size) {
        return Math.round(size * getResources().getDisplayMetrics().density);
    }

    private void show(Intent intent) {
        setIntent(intent);
        tag = intent.getStringExtra(Notifications.EXTRA_TAG);
        boolean goesOn = isTaken(tag);
        boolean goesBack = taken != null;
        // It may be over before this showed.
        if (tag == null || !goesOn && !Notifications.showsCall(this, tag)) {
            if (goesBack) show(new Intent(taken));
            else finish();
            return;
        }
        // In a call the screen may turn off, at the ear or by itself.
        int awake = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON;
        if (goesOn) getWindow().clearFlags(awake);
        else getWindow().addFlags(awake);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setGravity(Gravity.CENTER_HORIZONTAL);
        root.setBackgroundColor(getColor(R.color.call_background));
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            int top = insets.getSystemWindowInsetTop();
            int bottom = insets.getSystemWindowInsetBottom();
            view.setPadding(dp(24), dp(72) + top, dp(24), dp(48) + bottom);
            return insets;
        });

        byte[] picture = intent.getByteArrayExtra(EXTRA_PICTURE);
        if (picture != null) {
            ImageView face = new ImageView(this);
            face.setImageBitmap(BitmapFactory.decodeByteArray(picture, 0, picture.length));
            LinearLayout.LayoutParams place = new LinearLayout.LayoutParams(dp(112), dp(112));
            place.bottomMargin = dp(24);
            root.addView(face, place);
        }
        root.addView(text(intent.getStringExtra(EXTRA_NAME), 30));
        if (goesOn) {
            state = text(getString(R.string.connecting), 16);
            root.addView(state);
            time = new Chronometer(this);
            style(time, 16);
            root.addView(time);
            warning = text("", 14);
            root.addView(warning);
        } else {
            state = null;
            root.addView(text(intent.getStringExtra(EXTRA_KIND), 16));
        }
        root.addView(new View(this), new LinearLayout.LayoutParams(0, 0, 1));

        if (goesOn) {
            mute = button(R.string.action_mute, R.color.call_control,
                    () -> nativeMute(tag, !Calls.isMuted()));
            loudspeaker = button(R.string.action_loudspeaker_on, R.color.call_control,
                    () -> Calls.setLoudspeaker(!Calls.isLoud()));
            root.addView(row(mute, loudspeaker));
            root.addView(row(button(R.string.action_open, R.color.call_control, this::open)));
            root.addView(row(button(
                    R.string.action_hang_up, R.color.call_decline, this::decline)));
            showChanges();
        } else {
            root.addView(row(
                    button(R.string.action_decline, R.color.call_decline, this::decline),
                    button(R.string.action_answer, R.color.call_answer, this::answer)));
        }
        setContentView(root);
    }

    /** Shows how the call goes. */
    private void showChanges() {
        boolean talks = isTaken(Calls.notificationTag()) && Calls.talks();
        state.setVisibility(talks ? View.GONE : View.VISIBLE);
        time.setVisibility(talks ? View.VISIBLE : View.GONE);
        if (talks) {
            time.setBase(Calls.since());
            time.start();
        } else {
            time.stop();
        }
        String warns = Calls.warning();
        warning.setText(warns);
        warning.setVisibility(warns == null ? View.GONE : View.VISIBLE);
        mute.setText(Calls.isMuted() ? R.string.action_unmute : R.string.action_mute);
        loudspeaker.setText(Calls.isLoud()
                ? R.string.action_loudspeaker_off : R.string.action_loudspeaker_on);
        loudspeaker.setVisibility(Calls.canChoose() ? View.VISIBLE : View.GONE);
    }

    private LinearLayout row(Button... buttons) {
        LinearLayout row = new LinearLayout(this);
        for (Button button : buttons) row.addView(button);
        row.setLayoutParams(new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return row;
    }

    private TextView text(String words, int size) {
        TextView view = new TextView(this);
        view.setText(words);
        style(view, size);
        return view;
    }

    private void style(TextView view, int size) {
        view.setTextSize(size);
        view.setTextColor(Color.WHITE);
        view.setGravity(Gravity.CENTER);
        view.setPadding(0, 0, 0, dp(8));
    }

    private Button button(int label, int color, Runnable then) {
        Button button = new Button(this);
        button.setText(label);
        button.setTextSize(18);
        button.setAllCaps(false);
        button.setTextColor(Color.WHITE);
        button.setBackgroundTintList(getColorStateList(color));
        button.setMinHeight(dp(64));
        button.setOnClickListener(view -> then.run());
        button.setLayoutParams(
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        return button;
    }

    /** Declines the call, or hangs up. */
    private void decline() {
        String of = tag;
        if (isTaken(of)) ended();
        else leave();
        ConnectionService.decline(this, of);
    }

    private void answer() {
        // Without a PIN or the like, the app opens at once. Only the app can
        // ask for the microphone, and Android does not over the lock screen.
        if (!getSystemService(KeyguardManager.class).isDeviceLocked()
                || !Calls.allowed(Manifest.permission.RECORD_AUDIO)) {
            unlock(Notifications.answering(this, tag));
            return;
        }
        String of = tag;
        taken = new Intent(getIntent());
        began = false;
        MAIN.removeCallbacks(GIVE_UP);
        MAIN.postDelayed(GIVE_UP, GOES_ON_WITHIN);
        Notifications.cancel(this, of);
        show(getIntent());
        if (MainActivity.current() != null) {
            nativeTake(of);
        } else {
            startActivity(Notifications.answering(this, of)
                    .putExtra(Notifications.EXTRA_ANSWER, Notifications.ANSWER_TAKE_LOCKED));
        }
    }

    /** Opens the chat of the call. */
    private void open() {
        unlock(Notifications.opening(this, tag));
    }

    /** Has the user unlock the device, and starts the app then. */
    private void unlock(Intent then) {
        KeyguardManager keyguard = getSystemService(KeyguardManager.class);
        if (!keyguard.isKeyguardLocked()) {
            goTo(then);
            return;
        }
        keyguard.requestDismissKeyguard(this, new KeyguardManager.KeyguardDismissCallback() {
            @Override public void onDismissSucceeded() {
                goTo(then);
            }
        });
    }

    private void goTo(Intent app) {
        startActivity(app);
        // The app shows the call from here on.
        if (isTaken(tag)) taken = null;
        finish();
    }

    /** The user takes the call under the tag, with the device locked. */
    private static native void nativeTake(String tag);

    private static native void nativeMute(String tag, boolean muted);
}
