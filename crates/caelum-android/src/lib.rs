// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The apps on Android.
//!
//! `android-activity` loads the library the app makes of this in a
//! `NativeActivity` and calls
//! [`android_main`] on a dedicated thread. GPUI runs on gpui-mobile's
//! Android platform; the window opens once the native surface exists.

#[cfg(target_os = "android")]
mod audio;
#[cfg(target_os = "android")]
mod calls;
#[cfg(target_os = "android")]
mod ime;
#[cfg(target_os = "android")]
mod keystore;
#[cfg(target_os = "android")]
mod location;
#[cfg(target_os = "android")]
mod qr;
#[cfg(target_os = "android")]
mod video;
#[cfg(target_os = "android")]
mod wake;

/// What an app's `JNI_OnLoad` returns: the version of JNI it needs.
#[cfg(target_os = "android")]
pub const JNI_VERSION: i32 = 0x0001_0006;

#[cfg(target_os = "android")]
mod android {
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use ::jni::objects::{JObject, JValue};
    use caelum_core::{Notification, PushEndpoint, PushKeys, Storage};
    use caelum_ui::{
        BackHooks, BackgroundHooks, BackgroundState, Insets, NotificationAction,
        NotificationResponse, Notifier, PlatformHooks, PushHooks,
    };
    use gpui::{App, Application, TaskExt as _};
    use gpui_mobile::android::jni;

    fn init_logging() {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag(caelum_core::app().slug),
        );
    }

    #[unsafe(no_mangle)]
    fn android_main(app: android_activity::AndroidApp) {
        init_logging();
        jni::install_panic_hook();

        let Some(data_dir) = app.internal_data_path() else {
            log::error!("no internal data path");
            return;
        };
        crate::wake::keep_files_in(&data_dir);
        // Accounts running for a push stop before the UI starts them.
        crate::wake::ui_started();
        let _platform = jni::init_platform(&app);
        load_trust_store(&data_dir);
        // Secrets are sealed with a key in the Android Keystore.
        let sealer = Arc::new(crate::keystore::KeystoreSealer);
        let storage = match Storage::sealed(data_dir.join(caelum_core::app().slug), sealer) {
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
        // native window exists, or the user took a call with the device
        // locked.
        Application::with_platform(shared.into_rc())
            .with_assets(caelum_ui::Assets)
            .run(move |cx: &mut App| {
                caelum_ui::init(cx);
                if animations_off() {
                    log::info!("the system turned animations off");
                    cx.set_reduce_motion(true);
                }
                caelum_ui::observe_theme(color_system_bars, cx);
                let platform = jni::platform();
                let Some(platform) = platform.filter(|p| p.primary_window().is_none()) else {
                    use_night_mode(cx);
                    let window = caelum_ui::open_main_window(storage, hooks(), true, cx);
                    return window.detach_and_log_err(cx);
                };
                // Behind the lock screen, for a call the user took there: the
                // window opens once they unlock.
                let (there_tx, there) = async_channel::bounded(1);
                platform.set_on_init_window(move |_| {
                    there_tx.try_send(()).ok();
                });
                caelum_ui::prepare_main_window(storage, hooks(), true, cx);
                cx.spawn(async move |cx| {
                    if there.recv().await.is_ok() {
                        cx.update(|cx| {
                            use_night_mode(cx);
                            caelum_ui::show_main_window(cx).detach_and_log_err(cx);
                        });
                    }
                })
                .detach();
            });
        // GPUI makes its App once per process, so a later activity in this
        // process could not start. Android keeps a process whose connection
        // service ran when its task was removed, so end it here: the next
        // launch starts a fresh one.
        log::info!("quit; ending the process");
        std::process::exit(0);
    }

    /// Starts the theme in the system's light or dark mode.
    ///
    /// gpui-mobile's platform always reports dark, and its window reports
    /// light until the configuration next changes. GPUI takes the window's
    /// appearance as it opens it, so the window gets the system's night mode
    /// first. Later switches arrive as configuration changes.
    fn use_night_mode(cx: &mut App) {
        use gpui_mobile::android::window::WindowAppearance;

        let dark = jni::query_night_mode_via_jni();
        log::info!("system appearance: {}", if dark { "dark" } else { "light" });
        match jni::platform().and_then(|p| p.primary_window()) {
            Some(window) => window.set_appearance(if dark {
                WindowAppearance::Dark
            } else {
                WindowAppearance::Light
            }),
            None => log::warn!("no window to set the appearance of"),
        }
        caelum_ui::set_appearance(
            if dark {
                gpui::WindowAppearance::Dark
            } else {
                gpui::WindowAppearance::Light
            },
            cx,
        );
    }

    /// Whether the system turned animations off ("Remove animations" in
    /// Accessibility, or the animator scale in Developer options).
    fn animations_off() -> bool {
        use ::jni::objects::JValue;

        let scale = jni::with_env(|env| {
            let activity = jni::activity(env)?;
            let resolver = env
                .call_method(
                    &activity,
                    ::jni::jni_str!("getContentResolver"),
                    ::jni::jni_sig!("()Landroid/content/ContentResolver;"),
                    &[],
                )
                .and_then(|value| value.l())
                .map_err(|e| {
                    env.exception_clear();
                    e.to_string()
                })?;
            let settings = jni::find_app_class(env, "android.provider.Settings$Global")?;
            let name = env
                .new_string("animator_duration_scale")
                .map_err(|e| e.to_string())?;
            env.call_static_method(
                &settings,
                ::jni::jni_str!("getFloat"),
                ::jni::jni_sig!("(Landroid/content/ContentResolver;Ljava/lang/String;F)F"),
                &[
                    JValue::Object(&resolver),
                    JValue::Object(&name),
                    JValue::Float(1.0),
                ],
            )
            .and_then(|value| value.f())
            .map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
        });
        match scale {
            Ok(scale) => scale == 0.0,
            Err(e) => {
                log::warn!("reading the animation scale: {e}");
                false
            }
        }
    }

    /// Paints the status and navigation bars in the theme's background, with
    /// icons that contrast with it. Android 15 and later draw the app behind
    /// transparent bars and ignore the colors.
    fn color_system_bars(dark: bool, background: gpui::Rgba) {
        use gpui_mobile::{StatusBarContentStyle, SystemChromeStyle};

        let channel = |c: f32| (c.clamp(0., 1.) * 255.).round() as u32;
        let color =
            channel(background.r) << 16 | channel(background.g) << 8 | channel(background.b);
        let icons = if dark {
            StatusBarContentStyle::Light
        } else {
            StatusBarContentStyle::Dark
        };
        gpui_mobile::set_system_chrome_with_navigation_bar_style(
            &SystemChromeStyle {
                status_bar_color: Some(color),
                status_bar_style: icons,
                navigation_bar_color: Some(color),
            },
            icons,
        );
    }

    // On focus gain gpui-mobile snapshots getSystemWindowInsetBottom(),
    // which can include the IME even after it later closes. Use Android's
    // separate bar and IME insets so only the keyboard hook adds IME padding.
    static SAFE_BOTTOM: Mutex<Option<f32>> = Mutex::new(None);

    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_MainActivity_nativeBottomInsets(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
        safe: f32,
        keyboard: f32,
    ) {
        *SAFE_BOTTOM.lock().unwrap_or_else(|e| e.into_inner()) = Some(safe);
        gpui_mobile::set_keyboard_height(keyboard);
    }

    static BACK: Mutex<Option<async_channel::Sender<()>>> = Mutex::new(None);

    // The activity runs on Android's UI thread. Navigate on GPUI's thread.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_MainActivity_nativeBack(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
    ) {
        if let Some(sender) = BACK.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            sender.try_send(()).ok();
        }
    }

    fn back_hooks() -> BackHooks {
        let (sender, requested) = async_channel::unbounded();
        *BACK.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        BackHooks {
            requested,
            set_enabled: Rc::new(|enabled| {
                let result = jni::with_env(|env| {
                    let activity = jni::activity(env)?;
                    env.call_method(
                        &activity,
                        ::jni::jni_str!("setCanGoBack"),
                        ::jni::jni_sig!("(Z)V"),
                        &[JValue::Bool(enabled)],
                    )
                    .map_err(|e| {
                        env.exception_clear();
                        e.to_string()
                    })?;
                    Ok(())
                });
                if let Err(e) = result {
                    log::warn!("updating Back navigation: {e}");
                }
            }),
        }
    }

    /// Where what the user does with notifications goes: a channel to the
    /// window, or, until it exists, a queue.
    enum Opened {
        Waiting(Vec<NotificationResponse>),
        Open(async_channel::Sender<NotificationResponse>),
    }

    /// Hands what the user did with a notification to the window.
    pub(crate) fn notification_answered(tag: String, action: NotificationAction) {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *opened {
            Opened::Waiting(queue) => queue.push((tag, action)),
            Opened::Open(sender) => {
                sender.try_send((tag, action)).ok();
            }
        }
    }

    static OPENED: Mutex<Opened> = Mutex::new(Opened::Waiting(Vec::new()));

    /// Called by `im.caelum.app.MainActivity` on the UI thread when a
    /// notification opened it, perhaps before the library's window exists;
    /// `takes` if the user takes the call that the notification is about.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_MainActivity_nativeNotificationOpened(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
        tag: *mut std::ffi::c_void,
        takes: ::jni::sys::jboolean,
    ) {
        let tag = tag as ::jni::sys::jobject;
        let tag = jni::with_env(|env| {
            // SAFETY: `tag` is the call's String argument, a local reference
            // the JVM frees when this returns.
            let tag = unsafe { ::jni::objects::JObject::from_raw(env, tag) };
            Ok(jni::get_string(env, &tag))
        });
        let Ok(tag) = tag else { return };
        let action = match takes {
            true => NotificationAction::Answer,
            false => NotificationAction::Open,
        };
        notification_answered(tag, action);
    }

    /// A String argument that Java gave a native method.
    fn argument(env: &mut ::jni::EnvUnowned<'_>, text: &::jni::objects::JString<'_>) -> String {
        env.with_env(|env| -> ::jni::errors::Result<_> { text.try_to_string(env) })
            .resolve::<::jni::errors::LogErrorAndDefault>()
    }

    /// Called by `im.caelum.app.IncomingCallActivity` when the user takes the
    /// call under `tag` with the device locked.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_IncomingCallActivity_nativeTake<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        tag: ::jni::objects::JString<'local>,
    ) {
        notification_answered(argument(&mut env, &tag), NotificationAction::Take);
        jni::launch_without_window();
    }

    /// Called by `im.caelum.app.IncomingCallActivity` when the user turns the
    /// microphone off or on in the call under `tag`.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_IncomingCallActivity_nativeMute<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        tag: ::jni::objects::JString<'local>,
        muted: ::jni::sys::jboolean,
    ) {
        notification_answered(argument(&mut env, &tag), NotificationAction::Mute(muted));
    }

    /// Shows a notification through `im.caelum.app.Notifications`, replacing
    /// the one under `tag`.
    pub(crate) fn show_notification(tag: &str, notification: &Notification) {
        let result = jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.Notifications")?;
            let tag = env.new_string(tag).map_err(|e| e.to_string())?;
            let title = env
                .new_string(&notification.title)
                .map_err(|e| e.to_string())?;
            let body = env
                .new_string(notification.body())
                .map_err(|e| e.to_string())?;
            let picture = match &notification.picture {
                Some(png) => Some(env.byte_array_from_slice(png).map_err(|e| e.to_string())?),
                None => None,
            };
            let none = JObject::null();
            if notification.call {
                env.call_static_method(
                    &class,
                    ::jni::jni_str!("ring"),
                    ::jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[B)V"),
                    &[
                        JValue::Object(&tag),
                        JValue::Object(&title),
                        JValue::Object(&body),
                        picture
                            .as_ref()
                            .map_or(JValue::Object(&none), |picture| JValue::Object(picture)),
                    ],
                )
                .map_err(|e| {
                    env.exception_describe();
                    env.exception_clear();
                    e.to_string()
                })?;
                return Ok(());
            }
            let sender = match &notification.sender {
                Some(sender) => Some(env.new_string(sender).map_err(|e| e.to_string())?),
                None => None,
            };
            let text = env
                .new_string(&notification.text)
                .map_err(|e| e.to_string())?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("show"),
                ::jni::jni_sig!(
                    "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZZ[B)V"
                ),
                &[
                    JValue::Object(&tag),
                    JValue::Object(&title),
                    sender
                        .as_ref()
                        .map_or(JValue::Object(&none), |sender| JValue::Object(sender)),
                    JValue::Object(&text),
                    JValue::Bool(notification.actionable),
                    JValue::Bool(notification.sound),
                    picture
                        .as_ref()
                        .map_or(JValue::Object(&none), |picture| JValue::Object(picture)),
                ],
            )
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = result {
            log::warn!("showing a notification: {e}");
        }
    }

    /// Message notifications through `im.caelum.app.Notifications`.
    struct AndroidNotifier;

    impl Notifier for AndroidNotifier {
        fn show(&self, tag: &str, notification: &Notification, _: &mut App) {
            show_notification(tag, notification);
        }

        fn dismiss(&self, tag: &str, _: &mut App) {
            dismiss_notification(tag);
        }
    }

    pub(crate) fn dismiss_notification(tag: &str) {
        let result = call_static(
            "im.caelum.app.Notifications",
            ::jni::jni_str!("dismiss"),
            ::jni::jni_sig!("(Ljava/lang/String;)V"),
            &[tag],
        );
        if let Err(e) = result {
            log::warn!("removing a notification: {e}");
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

    /// Starts or stops `im.caelum.app.ConnectionService`.
    pub(crate) fn keep_alive(running: bool) {
        let result = jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.ConnectionService")?;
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

    /// Whether the accounts stay connected while the app is closed, as
    /// `im.caelum.app.StayConnected` keeps it.
    pub(crate) fn background_state() -> BackgroundState {
        let state = jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.StayConnected")?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("state"),
                ::jni::jni_sig!("()I"),
                &[],
            )
            .and_then(|state| state.i())
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })
        })
        .unwrap_or_else(|e| {
            log::warn!("asking whether to stay connected: {e}");
            0
        });
        let push = state & 4 != 0;
        BackgroundState {
            stay_connected: state & 1 != 0,
            decided: state & 2 != 0,
            push,
            push_app: push.then(push_app).flatten(),
            unrestricted: state & 8 != 0,
            follows: state & 16 != 0,
            shares: state & 16 != 0 && crate::wake::shares(),
        }
    }

    /// The name of the UnifiedPush distributor that pushes for the accounts.
    fn push_app() -> Option<String> {
        let name = jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.Push")?;
            let name = env
                .call_static_method(
                    &class,
                    ::jni::jni_str!("distributorName"),
                    ::jni::jni_sig!("()Ljava/lang/String;"),
                    &[],
                )
                .and_then(|name| name.l())
                .map_err(|e| {
                    env.exception_describe();
                    env.exception_clear();
                    e.to_string()
                })?;
            Ok(jni::get_string(env, &name))
        });
        match name {
            // Null, for none, comes as an empty string.
            Ok(name) => Some(name).filter(|name| !name.is_empty()),
            Err(e) => {
                log::warn!("asking which app pushes: {e}");
                None
            }
        }
    }

    fn set_stay_connected(on: bool) {
        let result = jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.StayConnected")?;
            env.call_static_method(
                &class,
                ::jni::jni_str!("set"),
                ::jni::jni_sig!("(Z)V"),
                &[JValue::Bool(on)],
            )
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = result {
            log::warn!("choosing whether to stay connected: {e}");
        }
        // Started again, the service knows whether Android should restart
        // it after the app is closed.
        keep_alive(true);
    }

    fn ask_unrestricted() {
        let result = call_static(
            "im.caelum.app.StayConnected",
            ::jni::jni_str!("askUnrestricted"),
            ::jni::jni_sig!("()V"),
            &[],
        );
        if let Err(e) = result {
            log::warn!("asking to run without battery limits: {e}");
        }
    }

    fn ask_to_follow() {
        let result = call_static(
            "im.caelum.app.Whereabouts",
            ::jni::jni_str!("askAlsoClosed"),
            ::jni::jni_sig!("()V"),
            &[],
        );
        if let Err(e) = result {
            log::warn!("asking to follow the device while closed: {e}");
        }
    }

    fn hooks() -> PlatformHooks {
        let (opened_tx, notification_actions) = async_channel::unbounded();
        {
            let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
            if let Opened::Waiting(queue) = &mut *opened {
                for answer in queue.drain(..) {
                    opened_tx.try_send(answer).ok();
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
                            bottom: SAFE_BOTTOM
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .unwrap_or(i.bottom),
                            left: i.left,
                            right: i.right,
                        }
                    })
                    .unwrap_or_default()
            })),
            keyboard_height: Some(Arc::new(gpui_mobile::keyboard_height)),
            back: Some(back_hooks()),
            ime: Some(Rc::new(crate::ime::connect)),
            edit_menu: Some(Rc::new(crate::ime::show_edit_menu)),
            select_handles: Some(Rc::new(crate::ime::draw_select_handles)),
            magnify: Some(Rc::new(crate::ime::magnify)),
            open_url: Some(Arc::new(|url: &str| {
                if let Err(e) = open_url(url) {
                    log::error!("opening {url}: {e}");
                }
            })),
            notifier: Some(Rc::new(AndroidNotifier)),
            notification_actions: Some(notification_actions),
            keep_alive: Some(Arc::new(keep_alive)),
            background: Some(BackgroundHooks {
                state: Arc::new(background_state),
                set: Arc::new(set_stay_connected),
                ask_unrestricted: Arc::new(ask_unrestricted),
                ask_to_follow: Arc::new(ask_to_follow),
            }),
            // `background` does this here.
            running: None,
            save_download: Some(Arc::new(save_download)),
            push: Some(push_hooks()),
            audio: Some(Rc::new(crate::audio::AndroidAudio)),
            calls: Some(Rc::new(crate::calls::AndroidCalls)),
            video: Some(Rc::new(crate::video::AndroidVideo)),
            open_file: Some(Arc::new(crate::audio::open_file)),
            qr_scanner: Some(crate::qr::scanner()),
            locate: Some(crate::location::locator()),
            follow_location: Some(crate::location::follower()),
            // GPUI's prompt opens gpui-mobile's picker.
            pick_file: None,
            // The Keystore keeps the secrets.
            passphrase_changed: None,
        }
    }

    /// Push endpoints for the window, as `im.caelum.app.Push` gets them.
    /// An account and its push endpoint, or `None` once it has none.
    type Endpoint = (String, Option<PushEndpoint>);

    static PUSH_ENDPOINTS: Mutex<Option<async_channel::Sender<Endpoint>>> = Mutex::new(None);

    fn push_hooks() -> PushHooks {
        let (sender, endpoints) = async_channel::unbounded();
        // A recreated activity runs android_main again and replaces this.
        *PUSH_ENDPOINTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        PushHooks {
            register: Arc::new(|account: &str, on: bool| {
                let method = if on {
                    ::jni::jni_str!("register")
                } else {
                    ::jni::jni_str!("unregister")
                };
                let result = call_static(
                    "im.caelum.app.Push",
                    method,
                    ::jni::jni_sig!("(Ljava/lang/String;)V"),
                    &[account],
                );
                if let Err(e) = result {
                    log::warn!("registering for push: {e}");
                }
            }),
            key: Arc::new(set_push_key),
            endpoints,
        }
    }

    /// Hands the key the account's pushes are signed with, or none, to
    /// `im.caelum.app.Push`, which registers with it.
    pub(crate) fn set_push_key(account: &str, key: Option<&str>) {
        let result = jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.Push")?;
            let account = env.new_string(account).map_err(|e| e.to_string())?;
            let key = key
                .map(|k| env.new_string(k))
                .transpose()
                .map_err(|e| e.to_string())?;
            let null = ::jni::objects::JObject::null();
            let key: &::jni::objects::JObject = match &key {
                Some(key) => key,
                None => &null,
            };
            env.call_static_method(
                &class,
                ::jni::jni_str!("setKey"),
                ::jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
                &[JValue::Object(&account), JValue::Object(key)],
            )
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })?;
            Ok(())
        });
        if let Err(e) = result {
            log::warn!("setting the push key: {e}");
        }
    }

    /// An account and its endpoint as Java gives them: a null URL for none.
    fn java_endpoint(
        env: &::jni::Env<'_>,
        account: &::jni::objects::JString<'_>,
        endpoint: &::jni::objects::JString<'_>,
        p256dh: &::jni::objects::JString<'_>,
        auth: &::jni::objects::JString<'_>,
    ) -> ::jni::errors::Result<Endpoint> {
        let string = |s: &::jni::objects::JString<'_>| match s.is_null() {
            true => Ok(None),
            false => s.try_to_string(env).map(Some),
        };
        let endpoint = match string(endpoint)? {
            None => None,
            Some(url) => {
                let keys = match (string(p256dh)?, string(auth)?) {
                    (Some(p256dh), Some(auth)) => Some(PushKeys { p256dh, auth }),
                    _ => None,
                };
                Some(PushEndpoint {
                    url,
                    keys,
                    gateway: None,
                })
            }
        };
        Ok((account.try_to_string(env)?, endpoint))
    }

    /// Called by `im.caelum.app.Push` with an account's new push
    /// endpoint, or a null one once it has none. Hands it to the UI, or
    /// says that the UI does not run.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_Push_nativeEndpoint<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        account: ::jni::objects::JString<'local>,
        endpoint: ::jni::objects::JString<'local>,
        p256dh: ::jni::objects::JString<'local>,
        auth: ::jni::objects::JString<'local>,
    ) -> ::jni::sys::jboolean {
        let got = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                java_endpoint(env, &account, &endpoint, &p256dh, &auth).map(Some)
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        let Some(got) = got else {
            // Nothing to tell anyone.
            return true;
        };
        match PUSH_ENDPOINTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            Some(sender) => {
                sender.try_send(got).ok();
                true
            }
            None => false,
        }
    }

    /// Runs `job` on a thread of its own, as waking accounts may wait for
    /// an earlier background run to stop.
    fn background(job: impl FnOnce() + Send + 'static) {
        let started = std::thread::Builder::new()
            .name("caelum-push".into())
            .spawn(job);
        if let Err(e) = started {
            log::error!("handling a push: {e}");
        }
    }

    /// Sets up what accounts running without the activity need, with the
    /// service as the context for calls into Java.
    fn background_context(env: &mut ::jni::Env<'_>, context: &::jni::objects::JObject<'_>) {
        // Without an activity, the JNI helpers find app classes through
        // the service. A no-op once the activity runs.
        if let Err(e) = jni::set_host_activity(env, context) {
            log::warn!("no context for Java calls: {e}");
        }
        if let Err(e) = set_ndk_context(env, context) {
            log::warn!("no Android context for native crates: {e}");
        }
    }

    /// Called by `im.caelum.app.ConnectionService` when a push arrived
    /// for an account while the app did not run, with the service as the
    /// context for calls into Java.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_ConnectionService_nativeWake<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        context: ::jni::objects::JObject<'local>,
        files_dir: ::jni::objects::JString<'local>,
        account: ::jni::objects::JString<'local>,
        content: ::jni::objects::JByteArray<'local>,
    ) {
        init_logging();
        // Without the activity, android_main never ran: panics in the
        // accounts woken here would otherwise go to stderr, which is lost.
        jni::install_panic_hook();
        let got = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                background_context(env, &context);
                Ok(Some((
                    files_dir.try_to_string(env)?,
                    account.try_to_string(env)?,
                    env.convert_byte_array(&content)?,
                )))
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        let Some((files_dir, account, content)) = got else {
            return;
        };
        load_trust_store(files_dir.as_ref());
        background(move || crate::wake::push(files_dir.into(), account, content));
    }

    /// Called by `im.caelum.app.ConnectionService` when it runs without the
    /// activity to keep the accounts connected, with the service as the
    /// context for calls into Java.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_ConnectionService_nativeStay<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        context: ::jni::objects::JObject<'local>,
        files_dir: ::jni::objects::JString<'local>,
    ) {
        init_logging();
        jni::install_panic_hook();
        let files_dir = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                background_context(env, &context);
                Ok(Some(files_dir.try_to_string(env)?))
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        let Some(files_dir) = files_dir else {
            return;
        };
        load_trust_store(files_dir.as_ref());
        background(move || crate::wake::stay(files_dir.into()));
    }

    /// Called by `im.caelum.app.ConnectionService` to learn whether an
    /// account shares where the user is.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_ConnectionService_nativeSharing<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        context: ::jni::objects::JObject<'local>,
        files_dir: ::jni::objects::JString<'local>,
    ) -> ::jni::sys::jboolean {
        init_logging();
        jni::install_panic_hook();
        let files_dir = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                background_context(env, &context);
                Ok(Some(files_dir.try_to_string(env)?))
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        files_dir.is_some_and(|files_dir| {
            crate::wake::keep_files_in(files_dir.as_ref());
            crate::wake::shares()
        })
    }

    /// Called by `im.caelum.app.ConnectionService` when the user pressed
    /// Mark as read (`kind` "read") or Reply ("reply", with the text) on a
    /// message notification, or Decline or Hang up ("decline") on a call's,
    /// with the service as the context for calls into Java. The UI takes it when it runs; otherwise the account starts in
    /// the background for it, as for a push.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_ConnectionService_nativeAnswer<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        context: ::jni::objects::JObject<'local>,
        files_dir: ::jni::objects::JString<'local>,
        tag: ::jni::objects::JString<'local>,
        kind: ::jni::objects::JString<'local>,
        reply: ::jni::objects::JString<'local>,
    ) {
        init_logging();
        jni::install_panic_hook();
        let got = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                background_context(env, &context);
                let reply = if reply.is_null() {
                    None
                } else {
                    Some(reply.try_to_string(env)?)
                };
                Ok(Some((
                    files_dir.try_to_string(env)?,
                    tag.try_to_string(env)?,
                    kind.try_to_string(env)?,
                    reply,
                )))
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        let Some((files_dir, tag, kind, reply)) = got else {
            return;
        };
        let action = match (kind.as_str(), reply) {
            ("read", _) => NotificationAction::MarkRead,
            ("reply", Some(text)) => NotificationAction::Reply(text),
            ("decline", _) => NotificationAction::Decline,
            _ => {
                log::warn!("unknown notification answer {kind}");
                return;
            }
        };
        load_trust_store(files_dir.as_ref());
        background(move || crate::wake::answer(files_dir.into(), tag, action));
    }

    /// Called by `im.caelum.app.ConnectionService` for
    /// `im.caelum.app.EndpointJob` when the distributor changed an
    /// account's endpoint while the UI did not run, with the job's service
    /// as the context for calls into Java.
    #[unsafe(no_mangle)]
    extern "system" fn Java_im_caelum_app_ConnectionService_nativeEndpoint<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: ::jni::objects::JClass<'local>,
        context: ::jni::objects::JObject<'local>,
        files_dir: ::jni::objects::JString<'local>,
        account: ::jni::objects::JString<'local>,
        endpoint: ::jni::objects::JString<'local>,
        p256dh: ::jni::objects::JString<'local>,
        auth: ::jni::objects::JString<'local>,
    ) {
        init_logging();
        jni::install_panic_hook();
        let got = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                background_context(env, &context);
                Ok(Some((
                    files_dir.try_to_string(env)?,
                    java_endpoint(env, &account, &endpoint, &p256dh, &auth)?,
                )))
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        let Some((files_dir, (account, endpoint))) = got else {
            return;
        };
        load_trust_store(files_dir.as_ref());
        background(move || crate::wake::endpoint(files_dir.into(), account, endpoint));
    }

    /// Sets the Application as the context crates such as hickory-resolver
    /// (the system's DNS servers) use, once per process. Without an
    /// activity nothing else does. The activity sets it again when it
    /// starts, which the patched ndk-context allows.
    fn set_ndk_context(
        env: &mut ::jni::Env<'_>,
        context: &::jni::objects::JObject<'_>,
    ) -> ::jni::errors::Result<()> {
        static SET: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        if SET.get().is_some() {
            return Ok(());
        }
        let application = env
            .call_method(
                context,
                ::jni::jni_str!("getApplicationContext"),
                ::jni::jni_sig!("()Landroid/content/Context;"),
                &[],
            )?
            .l()?;
        // Never deleted: the context must stay valid for the process.
        let application = env.new_global_ref(application)?.into_raw();
        let vm = env.get_java_vm()?;
        // SAFETY: a JavaVM and a global reference that is never deleted.
        unsafe { ndk_context::initialize_android_context(vm.get_raw().cast(), application.cast()) };
        let _ = SET.set(());
        Ok(())
    }

    /// Has TLS trust the certificate authorities Android trusts, read once
    /// per process through `im.caelum.app.TrustStore`, before any
    /// account connects. The lists of certificates they revoked are kept in
    /// the app's folder, `files_dir`. Needs the JNI helpers set up.
    fn load_trust_store(files_dir: &std::path::Path) {
        static DONE: std::sync::Once = std::sync::Once::new();
        DONE.call_once(|| {
            let lists = files_dir.join("revoked-certificates");
            let certificates = jni::with_env(|env| {
                let class = jni::find_app_class(env, "im.caelum.app.TrustStore")?;
                let array = env
                    .call_static_method(
                        &class,
                        ::jni::jni_str!("certificates"),
                        ::jni::jni_sig!("()[[B"),
                        &[],
                    )
                    .and_then(|v| v.l())
                    .and_then(|o| {
                        env.cast_local::<::jni::objects::JObjectArray<::jni::objects::JByteArray>>(
                            o,
                        )
                    })
                    .map_err(|e| e.to_string())?;
                let count = array.len(env).map_err(|e| e.to_string())?;
                let mut certificates = Vec::with_capacity(count);
                for i in 0..count {
                    let der = array
                        .get_element(env, i)
                        .and_then(|der| env.convert_byte_array(&der))
                        .map_err(|e| e.to_string())?;
                    certificates.push(der);
                }
                Ok(certificates)
            });
            match certificates {
                Ok(certificates) => {
                    log::info!("trusting {} certificate authorities", certificates.len());
                    caelum_core::tls::trust(certificates, lists);
                }
                Err(e) => {
                    log::error!("cannot read the trusted certificates: {e}");
                    // Then nothing verifies, and connections fail.
                    caelum_core::tls::trust(Vec::new(), lists);
                }
            }
        });
    }

    /// Copies a saved file into the user's downloads through
    /// `im.caelum.app.Downloads.save`, which says where it went.
    fn save_download(path: &std::path::Path, name: &str) -> Result<String, String> {
        jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.Downloads")?;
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

    /// Opens a web page through `MainActivity.openUrl`, as gpui-mobile's
    /// `open_url` only logs on Android.
    fn open_url(url: &str) -> Result<(), String> {
        jni::with_env(|env| {
            let class = jni::find_app_class(env, "im.caelum.app.MainActivity")?;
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
