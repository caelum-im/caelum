// SPDX-License-Identifier: GPL-3.0-or-later
package rocks.conflux.app;

import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.view.WindowInsets;

import java.lang.ref.WeakReference;

import dev.gpui.mobile.GpuiInputActivity;

/**
 * The Conflux activity: gpui-mobile's input activity plus soft-keyboard
 * height reporting, Enter handling and opening web pages. gpui-mobile reports
 * the keyboard height on iOS only, so this listens for IME insets and hands
 * the height, above the navigation bar and in density-independent pixels, to
 * the Rust side.
 */
public class ConfluxActivity extends GpuiInputActivity {
    private static WeakReference<ConfluxActivity> current = new WeakReference<>(null);

    private float lastKeyboard = -1f;

    /** Opens a web page in the browser. Called from Rust on any thread. */
    public static void openUrl(String url) {
        ConfluxActivity activity = current.get();
        if (activity == null) {
            Log.w("conflux", "no activity to open a page from");
            return;
        }
        activity.runOnUiThread(() -> {
            try {
                activity.startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
            } catch (ActivityNotFoundException e) {
                Log.w("conflux", "no app opens web pages", e);
            }
        });
    }

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        current = new WeakReference<>(this);
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((view, insets) -> {
            reportKeyboard(insets);
            return view.onApplyWindowInsets(insets);
        });
    }

    private void reportKeyboard(WindowInsets insets) {
        int keyboardPx;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            int ime = insets.getInsets(WindowInsets.Type.ime()).bottom;
            int bars = insets.getInsets(WindowInsets.Type.systemBars()).bottom;
            keyboardPx = Math.max(0, ime - bars);
        } else {
            keyboardPx = Math.max(0,
                    insets.getSystemWindowInsetBottom() - insets.getStableInsetBottom());
        }
        float keyboard = keyboardPx / getResources().getDisplayMetrics().density;
        if (keyboard != lastKeyboard) {
            lastKeyboard = keyboard;
            nativeKeyboardHeight(keyboard);
        }
    }

    /** Enter also becomes a key press in the UI, so single-line fields can submit. */
    @Override protected boolean handlesSoftEnter() {
        return true;
    }

    @Override protected void onSoftEnter() {
        nativeSoftEnter();
    }

    private static native void nativeKeyboardHeight(float height);

    private static native void nativeSoftEnter();
}
