// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The build script of the apps' desktop programs, run in the app's own
//! `desktop` directory. Embeds the icon and version information into the
//! Windows executable, and lets the macOS one start where ScreenCaptureKit is
//! missing.

fn main() {
    println!("cargo:rerun-if-changed=windows");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => {}
        Ok("macos") => {
            // It came with macOS 12.3.
            println!("cargo:rustc-link-arg-bins=-Wl,-weak_framework,ScreenCaptureKit");
            return;
        }
        _ => return,
    }
    let env = |name: &str| std::env::var(name).unwrap();
    let macros = [
        format!("VERSION_MAJOR={}", env("CARGO_PKG_VERSION_MAJOR")),
        format!("VERSION_MINOR={}", env("CARGO_PKG_VERSION_MINOR")),
        format!("VERSION_PATCH={}", env("CARGO_PKG_VERSION_PATCH")),
        format!("VERSION_STR=\"{}\"", env("CARGO_PKG_VERSION")),
    ];
    embed_resource::compile("windows/app.rc", &macros)
        .manifest_optional()
        .unwrap();
}
