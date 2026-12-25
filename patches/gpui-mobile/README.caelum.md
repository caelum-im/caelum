# gpui-mobile fc9bd578, patched for Caelum

Upstream: <https://github.com/itsbalamurali/gpui-mobile> at commit
fc9bd578b6e8966955b5888e8544bb3822b90701 (GPL-3.0-or-later OR
AGPL-3.0-or-later OR Apache-2.0; Caelum uses it under AGPL-3.0-or-later).
Only what Caelum builds is copied: `Cargo.toml`, the licenses and `src/`, less
`src/ios`, `src/components` (the widgets, whose `mod` line is taken out of
`src/lib.rs`) and the packages under `src/packages` other than `clipboard`.
The workspace uses this
copy through `[patch."https://github.com/itsbalamurali/gpui-mobile"]`, so it
must stay at the rev the workspace pins (see the GPUI pins in `Cargo.toml`).

Every change is in `patches/gpui-mobile.patch`, which `scripts/vendor.py` checks and
applies. Besides leaving out `components`, there are four.

## Text fields after the app was in the background

The first is in `AndroidWindow::init_window` (`src/android/window.rs`). When
Android handed back a surface, for example after the file picker or after
switching apps, `init_window` stored `active = true` without telling GPUI.
The `Resume` that follows then called `set_active(true)`, saw nothing change
and skipped GPUI's active-status callback. GPUI kept the window inactive, and
it drops focus events for inactive windows, so gpui-base inputs never emitted
`InputEvent::Focus`. Caelum never connected the field to the soft keyboard, so
no text field could be used until the app restarted. `init_window` now calls
`set_active(true)`, which tells GPUI.

Drop this patch when upstream reports activation from `init_window`.

## Two-finger pinches

GPUI 0.3.0's touch recognizer follows one contact and ignores the rest, and
it recognizes no pinch. On Android two fingers therefore only scrolled, so
pictures in Caelum's viewer could not be pinched to zoom (desktop platforms
send their own `PinchEvent`s). `src/pinch.rs` adds a `PinchTracker`, and the
`on_touch` handler in `AndroidWindow::on_input` (`src/android/window.rs`)
runs each raw contact through it before GPUI sees it:

- One finger passes through unchanged.
- When a second finger comes down, the first finger's GPUI contact is
  cancelled (so it does not turn into a tap, long press or pan), and a
  `PinchEvent` with phase `Started` is sent at the point between the fingers.
- While both are down, their movement becomes `PinchEvent`s whose `delta` is
  how much the distance between them grew (0.1 means 10% farther apart), at
  the point between them.
- When either finger lifts, the pinch ends (`Ended`). The other finger is
  kept from GPUI until it lifts too, so the content does not jump into a pan;
  putting a finger down again beside it starts a new pinch. A third finger
  is ignored.

The tracker's unit tests are in `src/pinch.rs`. This crate is not a
workspace member, so `cargo test -p gpui-mobile` does not run them. Drop this
patch when GPUI's recognizer sends pinches for touch.

## Volume and media keys

`process_input_events` (`src/android/jni.rs`) told Android that every key but
an unused Back was handled. Android changes the volume only when the app
leaves the key unhandled, so the volume buttons did nothing while Caelum was
open; the play and pause keys of a headset were lost the same way.
`key_falls_through_to_activity` now leaves both to Android. Upstream's
`GpuiActivity.dispatchKeyEvent` means to do this, but a `NativeActivity`'s
keys reach the native input queue before that method.

Drop this patch when upstream leaves these keys unhandled.

## Launching without a window

An activity that starts behind the lock screen gets no surface until the user
unlocks, and the event loop in `src/android/jni.rs` launched GPUI only once
there was one. A call answered on the lock screen could therefore not begin
where Caelum was not running yet. `launch_without_window()` has the loop
launch GPUI anyway. The `on_init_window` callback then says when a window can
be opened. Nothing changes for apps that do not call it.

Drop this patch when upstream can launch without a surface.
