// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The UI's audio and file opening through `im.caelum.app.Audio` and
//! `im.caelum.app.MediaProvider`, which use Android's media player and
//! recorder, and the apps that open files.

use std::path::Path;

use ::jni::objects::{JClass, JValue, JValueOwned};
use caelum_ui::{AudioDevice, AudioTask, PlaybackStatus};
use gpui_mobile::android::jni;

/// Runs `f` with the Java class `class`, clearing any exception it throws.
pub(crate) fn with_class<T>(
    class: &str,
    f: impl FnOnce(&mut ::jni::Env<'_>, &JClass<'_>) -> ::jni::errors::Result<T>,
) -> Result<T, String> {
    jni::with_env(|env| {
        let class = jni::find_app_class(env, class)?;
        f(env, &class).map_err(|e| {
            env.exception_describe();
            env.exception_clear();
            e.to_string()
        })
    })
}

fn with_audio<T>(
    f: impl FnOnce(&mut ::jni::Env<'_>, &JClass<'_>) -> ::jni::errors::Result<T>,
) -> Result<T, String> {
    with_class("im.caelum.app.Audio", f)
}

/// A Java string that may be null, as the methods answer.
pub(crate) fn optional_string(
    env: &mut ::jni::Env<'_>,
    value: JValueOwned<'_>,
) -> ::jni::errors::Result<Option<String>> {
    let object = value.l()?;
    if object.is_null() {
        return Ok(None);
    }
    Ok(Some(jni::get_string(env, &object)))
}

/// Calls a method without arguments or answer, logging a failure.
fn call_void(method: &'static ::jni::strings::JNIStr) {
    let result = with_audio(|env, class| {
        env.call_static_method(class, method, ::jni::jni_sig!("()V"), &[])
            .map(drop)
    });
    if let Err(e) = result {
        log::warn!("audio: {e}");
    }
}

/// Calls a method that takes a path and answers null, or what went wrong.
fn call_with_path(method: &'static ::jni::strings::JNIStr, path: &Path) -> Result<(), String> {
    let path = path.to_string_lossy().into_owned();
    let failed = with_audio(|env, class| {
        let path = env.new_string(&path)?;
        let value = env.call_static_method(
            class,
            method,
            ::jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::Object(&path)],
        )?;
        optional_string(env, value)
    })?;
    failed.map_or(Ok(()), Err)
}

pub struct AndroidAudio;

impl AudioDevice for AndroidAudio {
    fn play(&self, path: &Path) -> Result<(), String> {
        call_with_path(::jni::jni_str!("play"), path)
    }

    fn pause(&self) {
        call_void(::jni::jni_str!("pause"));
    }

    fn resume(&self) {
        call_void(::jni::jni_str!("resume"));
    }

    fn stop(&self) {
        call_void(::jni::jni_str!("stop"));
    }

    fn seek(&self, position_ms: u64) {
        let position = i32::try_from(position_ms).unwrap_or(i32::MAX);
        let result = with_audio(|env, class| {
            env.call_static_method(
                class,
                ::jni::jni_str!("seek"),
                ::jni::jni_sig!("(I)V"),
                &[JValue::Int(position)],
            )
            .map(drop)
        });
        if let Err(e) = result {
            log::warn!("seeking: {e}");
        }
    }

    fn status(&self) -> Option<PlaybackStatus> {
        let status = with_audio(|env, class| {
            let array = env
                .call_static_method(
                    class,
                    ::jni::jni_str!("status"),
                    ::jni::jni_sig!("()[J"),
                    &[],
                )?
                .l()?;
            if array.is_null() {
                return Ok(None);
            }
            let array = env.cast_local::<::jni::objects::JLongArray>(array)?;
            let mut values = [0i64; 4];
            array.get_region(env, 0, &mut values)?;
            Ok(Some(values))
        });
        match status {
            Ok(Some([position, duration, playing, finished])) => Some(PlaybackStatus {
                position_ms: u64::try_from(position).unwrap_or(0),
                duration_ms: u64::try_from(duration).ok().filter(|d| *d > 0),
                playing: playing != 0,
                finished: finished != 0,
            }),
            Ok(None) => None,
            Err(e) => {
                log::warn!("asking how playback stands: {e}");
                None
            }
        }
    }

    fn recording_extension(&self) -> String {
        with_audio(|env, class| {
            let value = env.call_static_method(
                class,
                ::jni::jni_str!("recordingExtension"),
                ::jni::jni_sig!("()Ljava/lang/String;"),
                &[],
            )?;
            optional_string(env, value)
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| "ogg".to_owned())
    }

    fn start_recording(&self, path: &Path) -> AudioTask<()> {
        // The Java side says what to tell the user.
        let started = call_with_path(::jni::jni_str!("startRecording"), path);
        Box::pin(std::future::ready(started))
    }

    fn level(&self) -> f32 {
        with_audio(|env, class| {
            env.call_static_method(class, ::jni::jni_str!("level"), ::jni::jni_sig!("()F"), &[])?
                .f()
        })
        .unwrap_or(0.0)
    }

    fn finish_recording(&self) -> AudioTask<u64> {
        let length = with_audio(|env, class| {
            env.call_static_method(
                class,
                ::jni::jni_str!("finishRecording"),
                ::jni::jni_sig!("()J"),
                &[],
            )?
            .j()
        });
        let length = length.and_then(|length| {
            u64::try_from(length).map_err(|_| "the recording failed".to_owned())
        });
        Box::pin(std::future::ready(length))
    }

    fn cancel_recording(&self) {
        call_void(::jni::jni_str!("cancelRecording"));
    }
}

/// Opens a downloaded file in another app, through
/// `im.caelum.app.MediaProvider.open`.
pub fn open_file(path: &Path, mime: &str) -> Result<(), String> {
    let path = path.to_string_lossy().into_owned();
    let failed = with_class("im.caelum.app.MediaProvider", |env, class| {
        let path = env.new_string(&path)?;
        let mime = env.new_string(mime)?;
        let value = env.call_static_method(
            class,
            ::jni::jni_str!("open"),
            ::jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::Object(&path), JValue::Object(&mime)],
        )?;
        optional_string(env, value)
    })?;
    failed.map_or(Ok(()), Err)
}
