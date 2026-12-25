// Vendored from gpui-mobile (https://github.com/itsbalamurali/gpui-mobile),
// src/android/java/dev/gpui/mobile/GpuiInputActivity.java
// at commit fc9bd578b6e8966955b5888e8544bb3822b90701.
// gpui-mobile is licensed GPL-3.0-or-later OR AGPL-3.0-or-later OR Apache-2.0;
// Caelum uses it under AGPL-3.0-or-later.
//
// Caelum mirrors the whole focused field in the proxy. Android handles
// composing spans, suggestions and surrounding-text queries in its EditText.
// Rust receives the resulting buffer and selection after each batch.
//
// The package and class name must stay as they are: gpui-mobile's Rust side
// exports JNI functions named Java_dev_gpui_mobile_GpuiInputActivity_*.
// scripts/check-android-java.py compares the two.
package dev.gpui.mobile;

import android.app.NativeActivity;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.text.TextWatcher;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.accessibility.AccessibilityManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;

/** NativeActivity with a UI-thread InputConnection for multistage IMEs. */
public class GpuiInputActivity extends NativeActivity {
    private InputProxy input;

    /**
     * Tells Rust whether an accessibility client (a screen reader, or UiAutomation, which
     * is what {@code uiautomator dump} and Appium use) is connected. AccessKit's Android
     * adapter never learns that one left, and GPUI rebuilds its whole accessibility tree on
     * every frame until told otherwise, so Rust stops building it when this says false.
     * AccessibilityManager's enabled state is true while a service or UiAutomation is bound.
     */
    private final AccessibilityManager.AccessibilityStateChangeListener a11yListener =
            enabled -> nativeA11yClients(enabled);

    @Override protected void onCreate(Bundle state) {
        // NativeActivity's dlopen alone does not register JNI native methods.
        try {
            String library = getPackageManager().getActivityInfo(getComponentName(),
                    PackageManager.GET_META_DATA).metaData.getString("android.app.lib_name");
            if (library != null) System.loadLibrary(library);
        } catch (PackageManager.NameNotFoundException error) {
            throw new IllegalStateException(error);
        }
        super.onCreate(state);
        AccessibilityManager manager = (AccessibilityManager) getSystemService(ACCESSIBILITY_SERVICE);
        if (manager != null) manager.addAccessibilityStateChangeListener(a11yListener);
    }

    @Override protected void onDestroy() {
        AccessibilityManager manager = (AccessibilityManager) getSystemService(ACCESSIBILITY_SERVICE);
        if (manager != null) manager.removeAccessibilityStateChangeListener(a11yListener);
        super.onDestroy();
    }

    /**
     * The leaf view NativeActivity draws its surface into: Rust attaches the accessibility
     * adapter (AccessKit) to it, so assistive technology and UiAutomator see GPUI's node
     * tree under it. The content is a stack of wrappers over that view, and the soft-keyboard
     * proxy is added after it, so child 0 is always the way down.
     */
    public View gpuiA11yHost() {
        View view = findViewById(android.R.id.content);
        while (view instanceof ViewGroup && ((ViewGroup) view).getChildCount() > 0) {
            view = ((ViewGroup) view).getChildAt(0);
        }
        return view;
    }

    private long keyboardSession;
    private boolean keyboardRequested;

    // gpui-mobile only reports transitions between zero and one focused
    // inputs. Caelum also reports direct field switches and app-side edits.
    public void gpuiShowKeyboard(int keyboardType, long session) {
        runOnUiThread(() -> {
            keyboardSession = session;
            keyboardRequested = true;
            if (input != null && input.editor != 0) showKeyboard();
        });
    }

    private void showKeyboard() {
        input.requestFocus();
        InputMethodManager imm = getSystemService(InputMethodManager.class);
        imm.restartInput(input);
        imm.showSoftInput(input, InputMethodManager.SHOW_IMPLICIT);
    }

    public void caelumSetEditor(long editor, String text, int anchor, int caret,
                                 int kind, boolean multiline) {
        runOnUiThread(() -> {
            if (input == null) {
                input = new InputProxy();
                input.setAlpha(0f);
                input.setPadding(0, 0, 0, 0);
                input.setSaveEnabled(false);
                input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
                input.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
                addContentView(input, new ViewGroup.LayoutParams(1, 1));
            }
            input.reset(editor, text, anchor, caret, kind, multiline);
            if (keyboardRequested) showKeyboard();
        });
    }

    public void gpuiHideKeyboard(long session) {
        runOnUiThread(() -> {
            keyboardSession = session;
            keyboardRequested = false;
            if (input == null) return;
            input.reset(0, "", 0, 0, 2, false);
            getSystemService(InputMethodManager.class).hideSoftInputFromWindow(input.getWindowToken(), 0);
            input.clearFocus();
        });
    }

    public void gpuiResetComposition(long session) {
        runOnUiThread(() -> {
            keyboardSession = session;
            if (input == null) return;
            BaseInputConnection.removeComposingSpans(input.getText());
            getSystemService(InputMethodManager.class).restartInput(input);
        });
    }

    private final class InputProxy extends EditText {
        private long editor;
        private int depth;
        private boolean multiline;
        private boolean enterPending;

        InputProxy() {
            super(GpuiInputActivity.this);
            addTextChangedListener(new TextWatcher() {
                public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
                public void onTextChanged(CharSequence s, int start, int before, int count) {}
                public void afterTextChanged(Editable text) { scheduleUpdate(); }
            });
        }

        // Hardware keys and the context menu can also edit the widget.
        // Wait until both the text and the cursor have been updated.
        private final Runnable update = this::publish;
        private void scheduleUpdate() {
            if (editor == 0 || depth != 0) return;
            removeCallbacks(update);
            post(update);
        }

        @Override protected void onSelectionChanged(int start, int end) {
            super.onSelectionChanged(start, end);
            scheduleUpdate();
        }

        void reset(long id, String text, int anchor, int caret, int kind, boolean multiline) {
            removeCallbacks(update);
            editor = 0;
            depth = 0;
            enterPending = false;
            this.multiline = multiline;
            int type = InputType.TYPE_CLASS_TEXT;
            int options = EditorInfo.IME_FLAG_NO_EXTRACT_UI;
            if (multiline) type |= InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            else options |= EditorInfo.IME_ACTION_DONE;
            if (kind == 0) {
                type |= InputType.TYPE_TEXT_FLAG_AUTO_CORRECT;
            } else if (kind == 1) {
                type |= InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS;
            } else {
                type |= InputType.TYPE_TEXT_VARIATION_PASSWORD | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
                options |= EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING;
            }
            setImeOptions(options);
            setInputType(type);
            setText(text);
            setSelection(anchor, caret);
            editor = id;
        }

        private void endEdit() {
            if (--depth == 0) publish();
        }

        private void publish() {
            if (editor == 0 || depth != 0) return;
            removeCallbacks(update);
            Editable text = getText();
            nativeEditorChanged(editor, text.toString(),
                    Selection.getSelectionStart(text), Selection.getSelectionEnd(text),
                    BaseInputConnection.getComposingSpanStart(text),
                    BaseInputConnection.getComposingSpanEnd(text), enterPending);
            enterPending = false;
        }

        @Override public boolean onKeyPreIme(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_BACK && event.getAction() == KeyEvent.ACTION_UP) {
                nativeIme(keyboardSession, 4, "", 0, 0);
            }
            return super.onKeyPreIme(code, event);
        }

        @Override public InputConnection onCreateInputConnection(EditorInfo info) {
            InputConnection connection = super.onCreateInputConnection(info);
            if (connection == null) return null;
            final long connectionEditor = editor;
            return new InputConnectionWrapper(connection, false) {
                @Override public boolean beginBatchEdit() {
                    if (connectionEditor != editor) return false;
                    depth++;
                    return super.beginBatchEdit();
                }
                @Override public boolean endBatchEdit() {
                    if (connectionEditor != editor) return false;
                    boolean result = super.endBatchEdit();
                    if (depth > 0) endEdit();
                    return result;
                }
                @Override public boolean setComposingText(CharSequence text, int cursor) {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try { return super.setComposingText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setComposingRegion(int start, int end) {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try { return super.setComposingRegion(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean finishComposingText() {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try { return super.finishComposingText(); }
                    finally { endEdit(); }
                }
                @Override public boolean commitText(CharSequence text, int cursor) {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try {
                        if ("\n".contentEquals(text)) {
                            super.finishComposingText();
                            if (!multiline) {
                                enterPending = true;
                                return true;
                            }
                        }
                        return super.commitText(text, cursor);
                    } finally { endEdit(); }
                }
                @Override public boolean setSelection(int start, int end) {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try { return super.setSelection(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingText(int before, int after) {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try { return super.deleteSurroundingText(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
                    if (connectionEditor != editor) return false;
                    depth++;
                    try { return super.deleteSurroundingTextInCodePoints(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean sendKeyEvent(KeyEvent event) {
                    if (connectionEditor != editor) return false;
                    if (event.getKeyCode() == KeyEvent.KEYCODE_ENTER) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) commitText("\n", 1);
                        return true;
                    }
                    return super.sendKeyEvent(event);
                }
                @Override public boolean performEditorAction(int action) {
                    if (connectionEditor != editor) return false;
                    return commitText("\n", 1);
                }
            };
        }
    }

    private static native void nativeEditorChanged(long editor, String text, int anchor, int caret,
                                                   int start, int end, boolean enter);

    private static native void nativeIme(long session, int kind, String text, int start, int end);

    private static native void nativeA11yClients(boolean connected);
}
