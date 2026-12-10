// SPDX-License-Identifier: GPL-3.0-or-later
package im.conflux.app;

import android.os.Build;
import android.os.Bundle;
import android.view.View;
import android.view.WindowInsets;

import dev.gpui.mobile.GpuiInputActivity;

/**
 * The Conflux activity: gpui-mobile's input activity plus soft-keyboard
 * height reporting and Enter handling. gpui-mobile reports the keyboard height on iOS only, so
 * this listens for IME insets and hands the height, above the navigation bar
 * and in density-independent pixels, to the Rust side.
 */
public class ConfluxActivity extends GpuiInputActivity {
    private float lastKeyboard = -1f;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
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
