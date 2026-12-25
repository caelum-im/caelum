//! Vireo for Linux, macOS and Windows.

// No console window for release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    caelum_core::start_app(&caelum_core::VIREO, caelum_xmpp::BACKEND);
    caelum_desktop::main()
}
