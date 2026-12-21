//! The UI's videos through `im.anemo.app.Video`, which uses Android's media
//! player.

use std::path::Path;
use std::rc::Rc;

use ::jni::objects::{Global, JByteBuffer, JLongArray, JObject, JValue};
use anemo_ui::{PlaybackStatus, VideoDevice, VideoFrame, VideoPlayer, VideoStatus};
use gpui_mobile::android::jni;

use crate::audio::with_class;

/// Bytes before the pixels in a picture's buffer: width and height.
const HEADER: usize = 8;

pub struct AndroidVideo;

impl VideoDevice for AndroidVideo {
    fn open(&self, path: &Path, _mime: &str) -> Result<Rc<dyn VideoPlayer>, String> {
        let path = path.to_string_lossy().into_owned();
        let player = with_class("im.anemo.app.Video", |env, class| {
            let path = env.new_string(&path)?;
            let video = env.new_object(
                class,
                ::jni::jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&path)],
            )?;
            env.new_global_ref(video)
        })
        .map_err(|e| {
            log::warn!("video: {e}");
            "Anemo cannot play this video".to_owned()
        })?;
        Ok(Rc::new(Player(player)))
    }
}

/// An `im.anemo.app.Video`.
struct Player(Global<JObject<'static>>);

impl Player {
    /// Runs `f` with the Java object, logging a failure.
    fn with<T>(
        &self,
        f: impl FnOnce(&mut ::jni::Env<'_>, &JObject<'_>) -> ::jni::errors::Result<T>,
    ) -> Option<T> {
        jni::with_env(|env| {
            f(env, &self.0).map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })
        })
        .inspect_err(|e| log::warn!("video: {e}"))
        .ok()
    }

    /// Calls a method without arguments or answer.
    fn call(&self, method: &'static ::jni::strings::JNIStr) {
        self.with(|env, video| {
            env.call_method(video, method, ::jni::jni_sig!("()V"), &[])
                .map(drop)
        });
    }
}

impl VideoPlayer for Player {
    fn play(&self) {
        self.call(::jni::jni_str!("play"));
    }

    fn pause(&self) {
        self.call(::jni::jni_str!("pause"));
    }

    fn seek(&self, position_ms: u64) {
        let position = i64::try_from(position_ms).unwrap_or(i64::MAX);
        self.with(|env, video| {
            env.call_method(
                video,
                ::jni::jni_str!("seek"),
                ::jni::jni_sig!("(J)V"),
                &[JValue::Long(position)],
            )
            .map(drop)
        });
    }

    fn set_muted(&self, muted: bool) {
        self.with(|env, video| {
            env.call_method(
                video,
                ::jni::jni_str!("setMuted"),
                ::jni::jni_sig!("(Z)V"),
                &[JValue::Bool(muted)],
            )
            .map(drop)
        });
    }

    fn status(&self) -> VideoStatus {
        let values = self
            .with(|env, video| {
                let array = env
                    .call_method(
                        video,
                        ::jni::jni_str!("status"),
                        ::jni::jni_sig!("()[J"),
                        &[],
                    )?
                    .l()?;
                let array = env.cast_local::<JLongArray>(array)?;
                let mut values = [0i64; 9];
                array.get_region(env, 0, &mut values)?;
                Ok(values)
            })
            // The app's own code failing is no better than the player's.
            .unwrap_or([0, -1, 0, 0, 0, 0, 1, 0, 0]);
        let [
            position,
            duration,
            playing,
            loading,
            finished,
            muted,
            failed,
            width,
            height,
        ] = values;
        let side = |side: i64| u32::try_from(side).ok().filter(|&s| s > 0);
        VideoStatus {
            playback: PlaybackStatus {
                position_ms: u64::try_from(position).unwrap_or(0),
                duration_ms: u64::try_from(duration).ok().filter(|d| *d > 0),
                playing: playing != 0,
                finished: finished != 0,
            },
            loading: loading != 0,
            muted: muted != 0,
            size: side(width).zip(side(height)),
            error: (failed != 0).then(|| "Android cannot play this video".to_owned()),
        }
    }

    fn frame(&self, fit: (u32, u32)) -> Option<VideoFrame> {
        let side = |side: u32| i32::try_from(side).unwrap_or(i32::MAX / 2);
        self.with(|env, video| {
            let buffer = env
                .call_method(
                    video,
                    ::jni::jni_str!("frame"),
                    ::jni::jni_sig!("(II)Ljava/nio/ByteBuffer;"),
                    &[JValue::Int(side(fit.0)), JValue::Int(side(fit.1))],
                )?
                .l()?;
            if buffer.is_null() {
                return Ok(None);
            }
            let buffer = env.cast_local::<JByteBuffer>(buffer)?;
            let address = env.get_direct_buffer_address(&buffer)?;
            let capacity = env.get_direct_buffer_capacity(&buffer)?;
            // SAFETY: the buffer is of that size, `buffer` keeps it alive,
            // and nothing writes to it until the next call of `frame`,
            // which this thread makes.
            let bytes = unsafe { std::slice::from_raw_parts(address.cast_const(), capacity) };
            Ok(picture(bytes))
        })
        .flatten()
    }
}

/// The picture in a buffer, which may be larger than it.
fn picture(bytes: &[u8]) -> Option<VideoFrame> {
    let (header, pixels) = bytes.split_at_checked(HEADER)?;
    let side = |at: usize| Some(u32::from_ne_bytes(header.get(at..at + 4)?.try_into().ok()?));
    let (width, height) = (side(0)?, side(4)?);
    let len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    Some(VideoFrame {
        width,
        height,
        bgra: pixels.get(..len)?.to_vec(),
    })
}

impl Drop for Player {
    fn drop(&mut self) {
        self.call(::jni::jni_str!("release"));
    }
}
