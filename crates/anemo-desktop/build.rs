//! Embeds the app icon and version information into the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=windows/anemo.rc");
    println!("cargo:rerun-if-changed=windows/anemo.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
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
