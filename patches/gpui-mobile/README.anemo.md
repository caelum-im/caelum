# gpui-mobile fc9bd578, patched for Anemo

Upstream: <https://github.com/itsbalamurali/gpui-mobile> at commit
fc9bd578b6e8966955b5888e8544bb3822b90701 (GPL-3.0-or-later OR
AGPL-3.0-or-later OR Apache-2.0; Anemo uses it under AGPL-3.0-or-later).
Only `src/`, `Cargo.toml` and the licenses are copied. The workspace uses this
copy through `[patch."https://github.com/itsbalamurali/gpui-mobile"]`, so it
must stay at the rev the workspace pins (see the GPUI pins in `Cargo.toml`).

The patch is in `AndroidWindow::init_window` (`src/android/window.rs`). When
Android handed back a surface, for example after the file picker or after
switching apps, `init_window` stored `active = true` without telling GPUI.
The `Resume` that follows then called `set_active(true)`, saw nothing change
and skipped GPUI's active-status callback. GPUI kept the window inactive, and
it drops focus events for inactive windows, so gpui-base inputs never emitted
`InputEvent::Focus`. Anemo never connected the field to the soft keyboard, so
no text field could be used until the app restarted. `init_window` now calls
`set_active(true)`, which tells GPUI.

Drop this patch when upstream reports activation from `init_window`.
