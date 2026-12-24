//! Embeds the app icon and version information into the Windows executable,
//! and lets the macOS one start where ScreenCaptureKit is missing.

fn main() {
    println!("cargo:rerun-if-changed=windows/anemo.rc");
    println!("cargo:rerun-if-changed=windows/anemo.ico");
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
    embed_resource::compile("windows/anemo.rc", &macros)
        .manifest_optional()
        .unwrap();
}
