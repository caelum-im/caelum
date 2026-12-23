// SPDX-License-Identifier: AGPL-3.0-or-later
package im.anemo.app;

import android.app.Activity;
import android.app.KeyguardManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.lang.ref.WeakReference;

/**
 * Someone calls while the device is locked: who, and whether to answer. It
 * shows over the lock screen in place of the app, whose chats nobody is to
 * see there, so answering asks to unlock the device first.
 */
public final class IncomingCallActivity extends Activity {
    private static final String EXTRA_NAME = "name";
    private static final String EXTRA_KIND = "kind";
    private static final String EXTRA_PICTURE = "picture";

    private static WeakReference<IncomingCallActivity> current = new WeakReference<>(null);

    private String tag;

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
            if (tag.equals(activity.tag)) activity.finish();
        });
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
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        current = new WeakReference<>(this);
        show(getIntent());
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        show(intent);
    }

    private int dp(int size) {
        return Math.round(size * getResources().getDisplayMetrics().density);
    }

    private void show(Intent intent) {
        tag = intent.getStringExtra(Notifications.EXTRA_TAG);
        // It may be over before this showed.
        if (tag == null || !Notifications.showsCall(this, tag)) {
            finish();
            return;
        }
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
        root.addView(text(intent.getStringExtra(EXTRA_KIND), 16));
        root.addView(new View(this), new LinearLayout.LayoutParams(0, 0, 1));

        LinearLayout buttons = new LinearLayout(this);
        buttons.addView(button(R.string.action_decline, R.color.call_decline, this::decline));
        buttons.addView(button(R.string.action_answer, R.color.call_answer, this::answer));
        root.addView(buttons, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        setContentView(root);
    }

    private TextView text(String words, int size) {
        TextView view = new TextView(this);
        view.setText(words);
        view.setTextSize(size);
        view.setTextColor(Color.WHITE);
        view.setGravity(Gravity.CENTER);
        view.setPadding(0, 0, 0, dp(8));
        return view;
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

    private void decline() {
        ConnectionService.decline(this, tag);
        finish();
    }

    private void answer() {
        getSystemService(KeyguardManager.class).requestDismissKeyguard(this,
                new KeyguardManager.KeyguardDismissCallback() {
                    @Override public void onDismissSucceeded() {
                        startActivity(Notifications.answering(IncomingCallActivity.this, tag));
                        finish();
                    }
                });
    }
}
