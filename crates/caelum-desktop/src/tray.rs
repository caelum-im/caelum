// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The icon in the system's tray while Caelum may go on without a window. It
//! opens the window, and quits. macOS has the Dock's icon for that.

#[cfg_attr(target_os = "linux", path = "tray/linux.rs")]
#[cfg_attr(windows, path = "tray/windows.rs")]
#[cfg_attr(not(any(target_os = "linux", windows)), path = "tray/none.rs")]
mod platform;

pub use platform::Tray;

/// What the user chose from the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub enum Chosen {
    Open,
    Quit,
}
