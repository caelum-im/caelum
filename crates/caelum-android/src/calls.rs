// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What calls use of the device, through `im.caelum.app.Calls`, `CallSound`,
//! `CallCamera` and `CallScreen`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use ::jni::objects::{JByteBuffer, JClass, JObject, JValue};
use ::jni::sys::{jboolean, jint, jlong};
use caelum_call::Devices;
use caelum_call::peer::Turned;
use caelum_call::picture::{Camera, I420, Listen};
use caelum_call::sound::{self, Io, Open, Opened};
use caelum_ui::{CallDevice, InCall};

use crate::audio::{optional_string, with_class};

const CALLS: &str = "im.caelum.app.Calls";
const SOUND: &str = "im.caelum.app.CallSound";
const CAMERA: &str = "im.caelum.app.CallCamera";
const SCREEN: &str = "im.caelum.app.CallScreen";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Numbers what Java has open for a call.
fn next_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

fn call_void(class: &str, method: &'static ::jni::strings::JNIStr) {
    let done = with_class(class, |env, class| {
        env.call_static_method(class, method, ::jni::jni_sig!("()V"), &[])
            .map(drop)
    });
    if let Err(e) = done {
        log::warn!("calls: {e}");
    }
}

fn call_bool(class: &str, method: &'static ::jni::strings::JNIStr) -> bool {
    let answer = with_class(class, |env, class| {
        env.call_static_method(class, method, ::jni::jni_sig!("()Z"), &[])?
            .z()
    });
    answer.unwrap_or_else(|e| {
        log::warn!("calls: {e}");
        false
    })
}

fn tell(class: &str, method: &'static ::jni::strings::JNIStr, on: bool) {
    let done = with_class(class, |env, class| {
        env.call_static_method(class, method, ::jni::jni_sig!("(Z)V"), &[JValue::Bool(on)])
            .map(drop)
    });
    if let Err(e) = done {
        log::warn!("calls: {e}");
    }
}

/// Opens what goes by `id`; the error is for the user.
fn open(class: &str, id: u64) -> Result<(), String> {
    start(class, ::jni::jni_str!("open"), id)
}

/// Has a class start something that goes by the number. It answers with what
/// is wrong, if anything is.
fn start(class: &str, method: &::jni::strings::JNIStr, id: u64) -> Result<(), String> {
    let problem = with_class(class, |env, class| {
        let value = env.call_static_method(
            class,
            method,
            ::jni::jni_sig!("(J)Ljava/lang/String;"),
            &[JValue::Long(id as jlong)],
        )?;
        optional_string(env, value)
    })?;
    problem.map_or(Ok(()), Err)
}

fn close(class: &str, id: u64) {
    let done = with_class(class, |env, class| {
        env.call_static_method(
            class,
            ::jni::jni_str!("close"),
            ::jni::jni_sig!("(J)V"),
            &[JValue::Long(id as jlong)],
        )
        .map(drop)
    });
    if let Err(e) = done {
        log::warn!("calls: {e}");
    }
}

/// Rings, or stops.
pub fn ring(on: bool) {
    tell(CALLS, ::jni::jni_str!("ring"), on);
}

pub struct AndroidCalls;

impl CallDevice for AndroidCalls {
    fn devices(&self) -> Devices {
        Devices {
            sound: Arc::new(Sound {
                cancels_echo: call_bool(SOUND, ::jni::jni_str!("cancelsEcho")),
            }),
            camera: Some(Arc::new(|| Ok(Box::new(Film::open()?)))),
            screen: Some(Arc::new(|| {
                let screen = Screen::choose()?;
                Ok(screen.map(|screen| Box::new(screen) as Box<dyn Camera>))
            })),
            network: Default::default(),
            relayed: false,
        }
    }

    fn ring(&self, on: bool) {
        ring(on);
    }

    fn in_call(&self, call: Option<InCall>) {
        let Some(call) = call else {
            return call_void(CALLS, ::jni::jni_str!("over"));
        };
        let done = with_class(CALLS, |env, class| {
            let name = env.new_string(&call.name)?;
            let tag = env.new_string(&call.tag)?;
            let none = JObject::null();
            let warning = call.warning.map(|w| env.new_string(w)).transpose()?;
            env.call_static_method(
                class,
                ::jni::jni_str!("goesOn"),
                ::jni::jni_sig!("(Ljava/lang/String;ZLjava/lang/String;ZZLjava/lang/String;)V"),
                &[
                    JValue::Object(&name),
                    JValue::Bool(call.pictures),
                    JValue::Object(&tag),
                    JValue::Bool(call.muted),
                    JValue::Bool(call.talks),
                    JValue::Object(warning.as_deref().unwrap_or(&none)),
                ],
            )
            .map(drop)
        });
        if let Err(e) = done {
            log::warn!("calls: {e}");
        }
    }

    fn can_share_screen(&self) -> bool {
        true
    }

    fn loudspeaker(&self) -> Option<bool> {
        match ROUTE.load(Ordering::Relaxed) {
            QUIET => Some(false),
            LOUD => Some(true),
            _ => None,
        }
    }

    fn set_loudspeaker(&self, on: bool) {
        tell(CALLS, ::jni::jni_str!("setLoudspeaker"), on);
    }

    fn has_other_camera(&self) -> bool {
        static BOTH: OnceLock<bool> = OnceLock::new();
        *BOTH.get_or_init(|| call_bool(CAMERA, ::jni::jni_str!("both")))
    }

    fn switch_camera(&self) {
        call_void(CAMERA, ::jni::jni_str!("turn"));
    }
}

/// Where the sound goes, if the user can choose.
static ROUTE: AtomicU8 = AtomicU8::new(0);
const QUIET: u8 = 1;
const LOUD: u8 = 2;

/// Called by `im.caelum.app.Calls` when that changes.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_Calls_routed<'local>(
    _env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    choice: jboolean,
    loud: jboolean,
) {
    let route = match (choice, loud) {
        (false, _) => 0,
        (true, false) => QUIET,
        (true, true) => LOUD,
    };
    ROUTE.store(route, Ordering::Relaxed);
}

/// The microphones and speakers that are open.
static IOS: Mutex<Option<HashMap<u64, Arc<Io>>>> = Mutex::new(None);

struct Sound {
    cancels_echo: bool,
}

struct OpenSound(u64);

impl Open for OpenSound {}

impl Drop for OpenSound {
    fn drop(&mut self) {
        lock(&IOS).get_or_insert_default().remove(&self.0);
        close(SOUND, self.0);
    }
}

impl sound::Devices for Sound {
    fn open(&self, io: Arc<Io>) -> Opened {
        let id = next_id();
        lock(&IOS).get_or_insert_default().insert(id, io);
        Opened {
            open: Some(Box::new(OpenSound(id))),
            problem: open(SOUND, id).err(),
        }
    }

    fn cancel_echo(&self) -> bool {
        self.cancels_echo
    }
}

fn io(id: jlong) -> Option<Arc<Io>> {
    lock(&IOS).as_ref()?.get(&(id as u64)).cloned()
}

/// A direct buffer's content. It is good for as long as the call from Java
/// that gave it, which nothing changes it during.
fn buffer<T>(env: &::jni::Env<'_>, buffer: &JByteBuffer<'_>) -> ::jni::errors::Result<*mut [T]> {
    let start = env.get_direct_buffer_address(buffer)?.cast::<T>();
    let count = env.get_direct_buffer_capacity(buffer)? / size_of::<T>();
    if !start.is_aligned() {
        return Err(::jni::errors::Error::NullPtr("an odd buffer"));
    }
    Ok(std::ptr::slice_from_raw_parts_mut(start, count))
}

/// What a picture's plane holds.
fn bytes<'a>(env: &::jni::Env<'_>, plane: &'a JByteBuffer<'_>) -> ::jni::errors::Result<&'a [u8]> {
    // SAFETY: the picture stays as it is until the call from Java returns,
    // and `plane` lives no longer than that. Bytes may have any value.
    Ok(unsafe { &*buffer(env, plane)? })
}

/// Called by `im.caelum.app.CallSound` with what the microphone heard.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallSound_heard<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
    samples: JByteBuffer<'local>,
    count: jint,
) {
    env.with_env(|env| -> ::jni::errors::Result<_> {
        if let Some(io) = io(id) {
            // SAFETY: the microphone's thread fills it again only after this.
            let samples = unsafe { &*buffer::<i16>(env, &samples)? };
            let count = usize::try_from(count).unwrap_or(0);
            io.heard(samples.iter().take(count).map(|s| f32::from(*s) / 32768.));
        }
        Ok(())
    })
    .resolve::<::jni::errors::LogErrorAndDefault>();
}

/// Called by `im.caelum.app.CallSound` for what to play next.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallSound_play<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
    samples: JByteBuffer<'local>,
    count: jint,
) {
    env.with_env(|env| -> ::jni::errors::Result<_> {
        // SAFETY: the speakers' thread takes it only after this, and nobody
        // else has it.
        let samples = unsafe { &mut *buffer::<i16>(env, &samples)? };
        let count = usize::try_from(count).unwrap_or(0).min(samples.len());
        let mut out = samples[..count].iter_mut();
        match io(id) {
            Some(io) => io.play(count, |sample| {
                if let Some(out) = out.next() {
                    *out = (sample.clamp(-1., 1.) * 32767.) as i16;
                }
            }),
            None => out.for_each(|out| *out = 0),
        }
        Ok(())
    })
    .resolve::<::jni::errors::LogErrorAndDefault>();
}

/// Called by `im.caelum.app.CallSound` when they are to be opened again: one
/// stopped working, or the user allowed the microphone.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallSound_failed<'local>(
    _env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
) {
    if let Some(io) = io(id) {
        io.fail();
    }
}

/// Where the camera's pictures go, by its number.
static FILM: Mutex<Option<(u64, SyncSender<I420>)>> = Mutex::new(None);
/// Whether the last picture came from the camera on the screen's side.
static FRONT: AtomicBool = AtomicBool::new(true);

struct Film {
    id: u64,
    pictures: Receiver<I420>,
}

impl Film {
    /// May wait for the user to allow it.
    fn open() -> Result<Self, String> {
        let id = next_id();
        // The latest counts: while one waits, others are left out.
        let (sender, pictures) = sync_channel(1);
        *lock(&FILM) = Some((id, sender));
        let film = Self { id, pictures };
        open(CAMERA, id)?;
        Ok(film)
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        lock(&FILM).take_if(|(id, _)| *id == self.id);
        close(CAMERA, self.id);
    }
}

impl Camera for Film {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        match self.pictures.recv_timeout(wait) {
            Ok(picture) => Ok(Some(picture)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err("The camera stopped working. Another app may use it.".into())
            }
        }
    }

    fn looks_at_user(&self) -> bool {
        FRONT.load(Ordering::Relaxed)
    }
}

/// Copies one plane of a picture, whose lines and samples may be apart.
fn plane(
    to: &mut Vec<u8>,
    from: &[u8],
    (width, height): (usize, usize),
    stride: usize,
    step: usize,
) -> Option<()> {
    for line in 0..height {
        let line = from.get(line * stride..)?;
        let line = line.get(..(width - 1) * step + 1)?;
        match step {
            1 => to.extend_from_slice(line),
            _ => to.extend(line.iter().step_by(step)),
        }
    }
    Some(())
}

/// Called by `im.caelum.app.CallCamera` with a picture of three planes.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallCamera_picture<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
    y: JByteBuffer<'local>,
    u: JByteBuffer<'local>,
    v: JByteBuffer<'local>,
    width: jint,
    height: jint,
    y_stride: jint,
    color_stride: jint,
    color_step: jint,
    turn: jint,
    front: jboolean,
) {
    let to = lock(&FILM)
        .as_ref()
        .filter(|(film, _)| *film == id as u64)
        .map(|(_, to)| to.clone());
    let Some(to) = to else { return };
    FRONT.store(front, Ordering::Relaxed);
    env.with_env(|env| -> ::jni::errors::Result<_> {
        let side = |side: jint| u32::try_from(side).ok().filter(|side| *side > 0);
        let sizes = [width, height, y_stride, color_stride, color_step].map(side);
        let [
            Some(w),
            Some(h),
            Some(y_stride),
            Some(color_stride),
            Some(step),
        ] = sizes
        else {
            return Ok(());
        };
        let whole = (w as usize, h as usize);
        let half = (whole.0.div_ceil(2), whole.1.div_ceil(2));
        let mut data = Vec::with_capacity(I420::length(w, h));
        let copied = plane(&mut data, bytes(env, &y)?, whole, y_stride as usize, 1)
            .and(plane(
                &mut data,
                bytes(env, &u)?,
                half,
                color_stride as usize,
                step as usize,
            ))
            .and(plane(
                &mut data,
                bytes(env, &v)?,
                half,
                color_stride as usize,
                step as usize,
            ));
        if copied.is_none() {
            log::debug!("a picture of the camera is smaller than it says");
            return Ok(());
        }
        let turned = match turn {
            90 => Turned::Quarter,
            180 => Turned::Half,
            270 => Turned::ThreeQuarters,
            _ => Turned::Upright,
        };
        let picture = I420 {
            width: w,
            height: h,
            data,
        };
        let _ = to.try_send(picture.upright(turned));
        Ok(())
    })
    .resolve::<::jni::errors::LogErrorAndDefault>();
}

/// Called by `im.caelum.app.CallCamera` when it sends no more pictures.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallCamera_lost<'local>(
    _env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
) {
    lock(&FILM).take_if(|(film, _)| *film == id as u64);
}

/// Where the pictures of the screen go, by its number.
static SHARED: Mutex<Option<(u64, Sender<I420>)>> = Mutex::new(None);
/// And where what plays there goes.
static HEARD: Mutex<Option<(u64, Listen)>> = Mutex::new(None);

/// The screen the user shares.
struct Screen {
    id: u64,
    pictures: Receiver<I420>,
    over: bool,
}

impl Screen {
    /// Waits for the user to choose; `None` if they chose nothing.
    fn choose() -> Result<Option<Self>, String> {
        let id = next_id();
        let (sender, pictures) = channel();
        *lock(&SHARED) = Some((id, sender));
        let screen = Self {
            id,
            pictures,
            over: false,
        };
        match open(SCREEN, id) {
            Ok(()) => Ok(Some(screen)),
            Err(nothing) if nothing.is_empty() => Ok(None),
            Err(why) => Err(why),
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        lock(&SHARED).take_if(|(id, _)| *id == self.id);
        lock(&HEARD).take_if(|(id, _)| *id == self.id);
        close(SCREEN, self.id);
    }
}

impl Camera for Screen {
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String> {
        match self.pictures.recv_timeout(wait) {
            // Only the latest counts.
            Ok(picture) => Ok(self.pictures.try_iter().last().or(Some(picture))),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                self.over = true;
                Ok(None)
            }
        }
    }

    fn is_over(&self) -> bool {
        self.over
    }

    fn listen(&mut self, to: Listen) -> bool {
        *lock(&HEARD) = Some((self.id, to));
        let started = start(SCREEN, ::jni::jni_str!("listen"), self.id);
        if let Err(why) = &started {
            log::info!("no sound of the screen: {why}");
        }
        started.is_ok()
    }
}

/// Called by `im.caelum.app.CallScreen` with what other apps play: samples of
/// one channel.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallScreen_sound<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
    samples: JByteBuffer<'local>,
    length: jint,
) {
    let to = lock(&HEARD)
        .as_ref()
        .filter(|(screen, _)| *screen == id as u64)
        .map(|(_, to)| to.clone());
    let Some(to) = to else { return };
    env.with_env(|env| -> ::jni::errors::Result<_> {
        let bytes = bytes(env, &samples)?;
        let length = usize::try_from(length).unwrap_or(0).min(bytes.len());
        let samples = bytes[..length].as_chunks::<2>().0.iter();
        let samples: Vec<f32> = samples
            .map(|sample| f32::from(i16::from_ne_bytes(*sample)) / 32768.)
            .collect();
        to(&samples);
        Ok(())
    })
    .resolve::<::jni::errors::LogErrorAndDefault>();
}

/// Called by `im.caelum.app.CallScreen` with a picture of the screen.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallScreen_picture<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
    pixels: JByteBuffer<'local>,
    width: jint,
    height: jint,
    stride: jint,
) {
    let to = lock(&SHARED)
        .as_ref()
        .filter(|(screen, _)| *screen == id as u64)
        .map(|(_, to)| to.clone());
    let Some(to) = to else { return };
    env.with_env(|env| -> ::jni::errors::Result<_> {
        let side = |side: jint| u32::try_from(side).unwrap_or(0);
        let pixels = bytes(env, &pixels)?;
        match I420::from_rgba(side(width), side(height), side(stride), pixels) {
            Ok(picture) => {
                let _ = to.send(picture);
            }
            Err(e) => log::debug!("a picture of the screen: {e:#}"),
        }
        Ok(())
    })
    .resolve::<::jni::errors::LogErrorAndDefault>();
}

/// Called by `im.caelum.app.CallScreen` when the user ended it.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_CallScreen_lost<'local>(
    _env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    id: jlong,
) {
    lock(&SHARED).take_if(|(screen, _)| *screen == id as u64);
}
