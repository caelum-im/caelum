//! Renders the main layouts offscreen with demo data and saves PNGs.
//!
//! ```text
//! cargo run -p conflux-ui --features demo --example screenshots -- docs/screenshots
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use conflux_core::Storage;
use conflux_ui::{ChatState, ConfluxApp, PlatformHooks};
use gpui::{AppContext as _, HeadlessAppContext, WindowAppearance, px, size};

struct Shot {
    name: &'static str,
    width: f32,
    height: f32,
    dark: bool,
    demo: bool,
    open: bool,
}

const SHOTS: &[Shot] = &[
    Shot {
        name: "desktop-light",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
    },
    Shot {
        name: "desktop-dark",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
    },
    Shot {
        name: "phone-list",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: false,
    },
    Shot {
        name: "phone-chat",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
    },
    Shot {
        name: "login",
        width: 900.,
        height: 640.,
        dark: false,
        demo: false,
        open: false,
    },
];

fn main() -> anyhow::Result<()> {
    let out = PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "screenshots".into()),
    );
    std::fs::create_dir_all(&out)?;
    for shot in SHOTS {
        let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new("Noto Sans"));
        let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
            gpui_platform::current_headless_renderer()
        });
        let data = tempfile::tempdir()?;
        let storage = Storage::new(data.path(), false)?;
        cx.update(|cx| {
            conflux_ui::init(cx);
            conflux_ui::set_appearance(
                if shot.dark {
                    WindowAppearance::Dark
                } else {
                    WindowAppearance::Light
                },
                cx,
            );
        });
        let window = cx.open_window(size(px(shot.width), px(shot.height)), |window, cx| {
            let chat = cx.new(|cx| ChatState::new(storage, cx));
            let room = shot.demo.then(|| conflux_ui::demo::populate(&chat, cx));
            let view = cx.new(|cx| ConfluxApp::new(chat, PlatformHooks::default(), window, cx));
            if let Some(room) = room.filter(|_| shot.open) {
                view.update(cx, |view, cx| view.demo_open(room, cx));
            }
            cx.new(|cx| gpui_base::Root::new(view, window, cx))
        })?;
        cx.run_until_parked();
        // Opening a window reports the platform appearance; override it after.
        cx.update(|cx| {
            conflux_ui::set_appearance(
                if shot.dark {
                    WindowAppearance::Dark
                } else {
                    WindowAppearance::Light
                },
                cx,
            )
        });
        // Two frames: the first lays out lists, the second paints them measured.
        for _ in 0..2 {
            cx.update_window(window.into(), |_, window, _| window.refresh())?;
            cx.run_until_parked();
        }
        let image = cx.capture_screenshot(window.into())?;
        let path = out.join(format!("{}.png", shot.name));
        image.save(&path)?;
        println!("{}", path.display());
    }
    Ok(())
}
