//! Finds out where the device is, through `im.anemo.app.Whereabouts`.

use std::sync::{Arc, Mutex};

use ::jni::objects::{JClass, JString};
use anemo_core::Location;
use anemo_ui::Locator;

/// Where the answer goes.
static ASKED: Mutex<Option<async_channel::Sender<Result<Location, String>>>> = Mutex::new(None);

pub fn locator() -> Locator {
    Arc::new(|| {
        let (sender, found) = async_channel::bounded(1);
        *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        let asked = crate::audio::with_class("im.anemo.app.Whereabouts", |env, class| {
            env.call_static_method(class, ::jni::jni_str!("find"), ::jni::jni_sig!("()V"), &[])?;
            Ok(())
        });
        if let Err(e) = asked {
            log::warn!("asking where the device is: {e}");
            answer(Err("The device could not find out where it is.".to_owned()));
        }
        found
    })
}

fn answer(found: Result<Location, String>) {
    if let Some(sender) = ASKED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = sender.try_send(found);
    }
}

/// Called by `im.anemo.app.Whereabouts` with where the device is, and how
/// many metres off that may be, below zero when not known; or with a
/// problem for the user.
#[unsafe(no_mangle)]
extern "system" fn Java_im_anemo_app_Whereabouts_located<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    latitude: ::jni::sys::jdouble,
    longitude: ::jni::sys::jdouble,
    accuracy: ::jni::sys::jdouble,
    problem: JString<'local>,
) {
    let problem = env
        .with_env(|env| -> ::jni::errors::Result<_> {
            if problem.is_null() {
                return Ok(None);
            }
            problem.try_to_string(env).map(Some)
        })
        .resolve::<::jni::errors::LogErrorAndDefault>();
    answer(match problem {
        Some(problem) => Err(problem),
        None => Location::new(latitude, longitude)
            .map(|mut here| {
                here.accuracy = (accuracy >= 0.).then_some(accuracy);
                here
            })
            .ok_or_else(|| "The device could not find out where it is.".to_owned()),
    });
}
