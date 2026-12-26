// Vendored unchanged from gpui-mobile (https://github.com/itsbalamurali/gpui-mobile),
// src/packages/clipboard/java/dev/gpui/mobile/GpuiClipboard.java
// at commit fc9bd578b6e8966955b5888e8544bb3822b90701.
// gpui-mobile is licensed GPL-3.0-or-later OR AGPL-3.0-or-later OR Apache-2.0;
// Caelum uses it under Apache-2.0: see LICENSE-APACHE next to this file.
//
// gpui-mobile's Rust side (its `clipboard` feature) calls
// dev.gpui.mobile.GpuiClipboard for GPUI's clipboard, so the package and class
// name must stay as they are.
package dev.gpui.mobile;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;

/**
 * Java helper for clipboard access on Android.
 *
 * <p>All public methods are {@code static} and called from Rust via JNI.</p>
 */
public final class GpuiClipboard {

    /**
     * Copy text to the clipboard.
     *
     * @param activity The current Activity.
     * @param text     The text to copy.
     */
    public static void setText(Activity activity, String text) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            ClipData clip = ClipData.newPlainText("text", text);
            cm.setPrimaryClip(clip);
        }
    }

    /**
     * Read text from the clipboard.
     *
     * @param activity The current Activity.
     * @return The clipboard text, or {@code null} if empty or not text.
     */
    public static String getText(Activity activity) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm == null || !cm.hasPrimaryClip()) return null;
        ClipData clip = cm.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        CharSequence text = clip.getItemAt(0).getText();
        return text != null ? text.toString() : null;
    }

    /**
     * Check if the clipboard has text content.
     *
     * @param activity The current Activity.
     * @return {@code true} if the clipboard contains text.
     */
    public static boolean hasText(Activity activity) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm == null || !cm.hasPrimaryClip()) return false;
        ClipData clip = cm.getPrimaryClip();
        return clip != null && clip.getItemCount() > 0 && clip.getItemAt(0).getText() != null;
    }

    private GpuiClipboard() {}
}
