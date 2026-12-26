// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Finds out where the device is, through `im.caelum.app.Whereabouts`.

use std::sync::{Arc, Mutex};

use ::jni::objects::{JClass, JString};
use caelum_core::{Following, Location, LocationFollower};
use caelum_ui::Locator;

/// Where the answer goes.
static ASKED: Mutex<Option<async_channel::Sender<Result<Location, String>>>> = Mutex::new(None);

type Found = Result<Location, String>;

/// Who follows the device: accounts share one search.
struct Followers {
    /// The number the last one got.
    last: u64,
    each: Vec<(u64, async_channel::Sender<Found>)>,
}

static FOLLOWERS: Mutex<Followers> = Mutex::new(Followers {
    last: 0,
    each: Vec::new(),
});

const LOST: &str = "The device could not find out where it is.";

/// Follows the device, also while the app is in the background: the
/// foreground service then says that it does.
pub fn follower() -> LocationFollower {
    Arc::new(|| {
        let (sender, places) = async_channel::unbounded();
        let mut followers = FOLLOWERS.lock().unwrap_or_else(|e| e.into_inner());
        followers.last += 1;
        let id = followers.last;
        followers.each.push((id, sender));
        drop(followers);
        // Java answers each call, so one that joins hears of a refusal too.
        if let Err(e) = call(::jni::jni_str!("follow")) {
            log::warn!("following the device: {e}");
            followed(Err(LOST.to_owned()));
        }
        Following::new(places, move || {
            let mut followers = FOLLOWERS.lock().unwrap_or_else(|e| e.into_inner());
            followers.each.retain(|(other, _)| *other != id);
            if followers.each.is_empty()
                && let Err(e) = call(::jni::jni_str!("unfollow"))
            {
                log::warn!("no longer following the device: {e}");
            }
        })
    })
}

/// Tells everyone who follows the device; a problem ends that.
fn followed(found: Found) {
    let mut followers = FOLLOWERS.lock().unwrap_or_else(|e| e.into_inner());
    for (_, sender) in &followers.each {
        let _ = sender.try_send(found.clone());
    }
    if found.is_err() {
        followers.each.clear();
    }
}

/// Calls a method of `im.caelum.app.Whereabouts` that takes and gives
/// nothing.
fn call(method: &'static ::jni::strings::JNIStr) -> Result<(), String> {
    crate::audio::with_class("im.caelum.app.Whereabouts", |env, class| {
        env.call_static_method(class, method, ::jni::jni_sig!("()V"), &[])?;
        Ok(())
    })
}

/// Asks once.
pub fn locator() -> Locator {
    Arc::new(|| {
        let (sender, found) = async_channel::bounded(1);
        *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        if let Err(e) = call(::jni::jni_str!("find")) {
            log::warn!("asking where the device is: {e}");
            answer(Err(LOST.to_owned()));
        }
        found
    })
}

fn answer(found: Result<Location, String>) {
    if let Some(sender) = ASKED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = sender.try_send(found);
    }
}

/// Called by `im.caelum.app.Whereabouts` with where the device is, and how
/// many metres off that may be, below zero when not known; or with a
/// problem for the user. `following` says which of the two asked.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_Whereabouts_located<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    following: ::jni::sys::jboolean,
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
    let found = match problem {
        Some(problem) => Err(problem),
        None => Location::new(latitude, longitude)
            .map(|mut here| {
                here.accuracy = (accuracy >= 0.).then_some(accuracy);
                here
            })
            .ok_or_else(|| LOST.to_owned()),
    };
    match following {
        true => followed(found),
        false => answer(found),
    }
}
