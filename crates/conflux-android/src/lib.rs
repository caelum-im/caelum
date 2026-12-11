//! Conflux for Android.
//!
//! `android-activity` loads this library in a `NativeActivity` and calls
//! [`android_main`] on a dedicated thread. GPUI runs on gpui-mobile's
//! Android platform; the window opens once the native surface exists.

#[cfg(target_os = "android")]
mod keystore;

#[cfg(target_os = "android")]
mod android {
    use std::sync::{Arc, Mutex};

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
        let _platform = jni::init_platform(&app);
        // Secrets are sealed with a key in the Android Keystore.
        let sealer = Arc::new(crate::keystore::KeystoreSealer);
        let storage = match Storage::sealed(data_dir.join("conflux"), sealer) {
            Ok(storage) => storage,
            Err(e) => {
                log::error!("cannot open storage: {e:#}");
                return;
            }
        };

        let Some(shared) = jni::shared_platform() else {
            log::error!("gpui-mobile platform unavailable");
            return;
        };

        // Blocks until the activity is destroyed. The closure runs once the
        // native window exists.
        Application::with_platform(shared.into_rc())
            .with_assets(conflux_ui::Assets)
            .run(move |cx: &mut App| {
                conflux_ui::init(cx);
                if let Err(e) = conflux_ui::open_main_window(storage, hooks(), true, cx) {
                    log::error!("cannot open window: {e:#}");
                }
            });
    }

    /// Called by `rocks.conflux.app.ConfluxActivity` on the UI thread whenever
    /// the soft keyboard's height (in logical pixels) changes. gpui-mobile
    /// stores it and forces a redraw.
    #[unsafe(no_mangle)]
    extern "system" fn Java_rocks_conflux_app_ConfluxActivity_nativeKeyboardHeight(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
        height: f32,
    ) {
        gpui_mobile::set_keyboard_height(height.max(0.));
    }

    /// Enter presses from the soft keyboard, for the current window.
    static SOFT_ENTER: Mutex<Option<async_channel::Sender<()>>> = Mutex::new(None);

    /// Called by `rocks.conflux.app.ConfluxActivity` on the UI thread when the
    /// soft keyboard sends Enter, after the text before it was handed over.
    #[unsafe(no_mangle)]
    extern "system" fn Java_rocks_conflux_app_ConfluxActivity_nativeSoftEnter(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
    ) {
        if let Some(sender) = SOFT_ENTER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            sender.try_send(()).ok();
        }
    }

    fn hooks() -> PlatformHooks {
        let (sender, soft_enter) = async_channel::unbounded();
        // A recreated activity runs android_main again and replaces this.
        *SOFT_ENTER.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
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
            soft_enter: Some(soft_enter),
            open_url: Some(Arc::new(|url: &str| {
                if let Err(e) = open_url(url) {
                    log::error!("opening {url}: {e}");
                }
            })),
        }
    }

    /// Opens a web page through `ConfluxActivity.openUrl`, as gpui-mobile's
    /// `open_url` only logs on Android.
    fn open_url(url: &str) -> Result<(), String> {
        use ::jni::objects::JValue;
        jni::with_env(|env| {
            let class = jni::find_app_class(env, "rocks.conflux.app.ConfluxActivity")?;
            let url = env.new_string(url).map_err(|e| e.to_string())?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("openUrl"),
                ::jni::jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&url)],
            )
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        })
    }
}
