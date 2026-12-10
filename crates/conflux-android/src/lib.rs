//! Conflux for Android.
//!
//! `android-activity` loads this library in a `NativeActivity` and calls
//! [`android_main`] on a dedicated thread. GPUI runs on gpui-mobile's
//! Android platform; the window opens once the native surface exists.

#[cfg(target_os = "android")]
mod android {
    use std::sync::Arc;

    use conflux_core::Storage;
    use conflux_ui::{Insets, PlatformHooks};
    use gpui::{App, Application};
    use gpui_mobile::android::jni;

    #[unsafe(no_mangle)]
    fn android_main(app: android_activity::AndroidApp) {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("conflux"),
        );
        jni::install_panic_hook();

        let Some(data_dir) = app.internal_data_path() else {
            log::error!("no internal data path");
            return;
        };
        // App-private storage; there is no OS keyring to use here.
        let storage = match Storage::new(data_dir.join("conflux"), false) {
            Ok(storage) => storage,
            Err(e) => {
                log::error!("cannot open storage: {e:#}");
                return;
            }
        };

        let _platform = jni::init_platform(&app);
        let Some(shared) = jni::shared_platform() else {
            log::error!("gpui-mobile platform unavailable");
            return;
        };

        // Blocks until the activity is destroyed. The closure runs once the
        // native window exists.
        Application::with_platform(shared.into_rc()).run(move |cx: &mut App| {
            conflux_ui::init(cx);
            if let Err(e) = conflux_ui::open_main_window(storage, hooks(), true, cx) {
                log::error!("cannot open window: {e:#}");
            }
        });
    }

    /// Called by `im.conflux.app.ConfluxActivity` on the UI thread whenever
    /// the soft keyboard's height (in logical pixels) changes. gpui-mobile
    /// stores it and forces a redraw.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_conflux_app_ConfluxActivity_nativeKeyboardHeight(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
        height: f32,
    ) {
        gpui_mobile::set_keyboard_height(height.max(0.));
    }

    fn hooks() -> PlatformHooks {
        PlatformHooks {
            safe_area: Some(Arc::new(|| {
                jni::platform()
                    .and_then(|p| p.primary_window())
                    .map(|w| {
                        let i = w.safe_area_insets_logical();
                        Insets {
                            top: i.top,
                            bottom: i.bottom,
                            left: i.left,
                            right: i.right,
                        }
                    })
                    .unwrap_or_default()
            })),
            keyboard_height: Some(Arc::new(gpui_mobile::keyboard_height)),
        }
    }
}
