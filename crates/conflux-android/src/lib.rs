//! Conflux for Android.
//!
//! `android-activity` loads this library in a `NativeActivity` and calls
//! [`android_main`] on a dedicated thread. GPUI runs on gpui-mobile's
//! Android platform; the window opens once the native surface exists.

#[cfg(target_os = "android")]
mod keystore;

#[cfg(target_os = "android")]
mod android {
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use ::jni::objects::JValue;
    use conflux_core::{Notification, Storage};
    use conflux_ui::{Insets, Notifier, PlatformHooks};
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
        // GPUI makes its App once per process, so a later activity in this
        // process could not start. Android keeps a process whose connection
        // service ran when its task was removed, so end it here: the next
        // launch starts a fresh one.
        log::info!("quit; ending the process");
        std::process::exit(0);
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

    /// Where activated notifications' tags go: a channel to the window, or,
    /// until it exists, a queue.
    enum Opened {
        Waiting(Vec<String>),
        Open(async_channel::Sender<String>),
    }

    static OPENED: Mutex<Opened> = Mutex::new(Opened::Waiting(Vec::new()));

    /// Called by `rocks.conflux.app.ConfluxActivity` on the UI thread when a
    /// notification opened it, perhaps before the library's window exists.
    #[unsafe(no_mangle)]
    extern "system" fn Java_rocks_conflux_app_ConfluxActivity_nativeNotificationOpened(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
        tag: *mut std::ffi::c_void,
    ) {
        let tag = tag as ::jni::sys::jobject;
        let tag = jni::with_env(|env| {
            // SAFETY: `tag` is the call's String argument, a local reference
            // the JVM frees when this returns.
            let tag = unsafe { ::jni::objects::JObject::from_raw(env, tag) };
            Ok(jni::get_string(env, &tag))
        });
        let Ok(tag) = tag else { return };
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *opened {
            Opened::Waiting(queue) => queue.push(tag),
            Opened::Open(sender) => {
                sender.try_send(tag).ok();
            }
        }
    }

    /// Message notifications through `rocks.conflux.app.Notifications`.
    struct AndroidNotifier;

    impl Notifier for AndroidNotifier {
        fn show(&self, tag: &str, notification: &Notification, _: &mut App) {
            let result = call_static(
                "rocks.conflux.app.Notifications",
                ::jni::jni_str!("show"),
                ::jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
                &[tag, &notification.title, &notification.body()],
            );
            if let Err(e) = result {
                log::warn!("showing a notification: {e}");
            }
        }

        fn dismiss(&self, tag: &str, _: &mut App) {
            let result = call_static(
                "rocks.conflux.app.Notifications",
                ::jni::jni_str!("dismiss"),
                ::jni::jni_sig!("(Ljava/lang/String;)V"),
                &[tag],
            );
            if let Err(e) = result {
                log::warn!("removing a notification: {e}");
            }
        }
    }

    /// Calls a static `void` method of an app class with string arguments.
    fn call_static(
        class: &str,
        method: &::jni::strings::JNIStr,
        signature: ::jni::signature::MethodSignature<'_, '_>,
        args: &[&str],
    ) -> Result<(), String> {
        jni::with_env(|env| {
            let class = jni::find_app_class(env, class)?;
            let mut strings = Vec::with_capacity(args.len());
            for arg in args {
                strings.push(env.new_string(arg).map_err(|e| e.to_string())?);
            }
            let values: Vec<JValue> = strings.iter().map(|s| JValue::Object(s)).collect();
            env.call_static_method(&class, method, signature, &values)
                .map_err(|e| {
                    env.exception_describe();
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok(())
        })
    }

    /// Starts or stops `rocks.conflux.app.ConnectionService`.
    fn keep_alive(running: bool) {
        let result = jni::with_env(|env| {
            let class = jni::find_app_class(env, "rocks.conflux.app.ConnectionService")?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("setRunning"),
                ::jni::jni_sig!("(Z)V"),
                &[JValue::Bool(running)],
            )
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = result {
            log::warn!("keeping the connections alive: {e}");
        }
    }

    fn hooks() -> PlatformHooks {
        let (sender, soft_enter) = async_channel::unbounded();
        // A recreated activity runs android_main again and replaces this.
        *SOFT_ENTER.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        let (opened_tx, notification_opened) = async_channel::unbounded();
        {
            let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
            if let Opened::Waiting(queue) = &mut *opened {
                for tag in queue.drain(..) {
                    opened_tx.try_send(tag).ok();
                }
            }
            *opened = Opened::Open(opened_tx);
        }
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
            notifier: Some(Rc::new(AndroidNotifier)),
            notification_opened: Some(notification_opened),
            keep_alive: Some(Arc::new(keep_alive)),
            save_download: Some(Arc::new(save_download)),
        }
    }

    /// Copies a saved file into the user's downloads through
    /// `rocks.conflux.app.Downloads.save`, which says where it went.
    fn save_download(path: &std::path::Path, name: &str) -> Result<String, String> {
        jni::with_env(|env| {
            let class = jni::find_app_class(env, "rocks.conflux.app.Downloads")?;
            let path = env
                .new_string(path.to_string_lossy())
                .map_err(|e| e.to_string())?;
            let name = env.new_string(name).map_err(|e| e.to_string())?;
            let place = env
                .call_static_method(
                    &class,
                    ::jni::jni_str!("save"),
                    ::jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&path), JValue::Object(&name)],
                )
                .and_then(|place| place.l())
                .map_err(|e| {
                    // Downloads.save logged the Java side.
                    env.exception_clear();
                    log::warn!("saving to the downloads: {e}");
                    "it could not be copied to the downloads".to_owned()
                })?;
            Ok(jni::get_string(env, &place))
        })
    }

    /// Opens a web page through `ConfluxActivity.openUrl`, as gpui-mobile's
    /// `open_url` only logs on Android.
    fn open_url(url: &str) -> Result<(), String> {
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
