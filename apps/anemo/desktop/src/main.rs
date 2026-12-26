// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Anemo for Linux, macOS and Windows.

// No console window for release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    caelum_core::start_app(&caelum_core::ANEMO, caelum_matrix::BACKEND);
    caelum_core::set_licenses(include_str!("../../licenses.json"));
    caelum_desktop::main()
}
