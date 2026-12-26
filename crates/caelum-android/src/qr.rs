// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Opens `im.caelum.app.QrScanActivity`, which scans Matrix verification and
//! sign-in codes, and reads the codes in its camera's frames.

use std::sync::{Arc, Mutex};

use ::jni::objects::{JByteArray, JClass};
use caelum_ui::QrScanner;
use gpui_mobile::android::jni;

/// Where codes go: the window's scanner.
static SCANNED: Mutex<Option<async_channel::Sender<Option<Vec<u8>>>>> = Mutex::new(None);

/// The scanner for the window, replacing an earlier window's.
pub fn scanner() -> QrScanner {
    let (sender, scanned) = async_channel::unbounded();
    *SCANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
    QrScanner {
        open: Arc::new(open),
        scanned,
        view: None,
        is_there: None,
    }
}

fn open() -> Result<(), String> {
    let failed = crate::audio::with_class("im.caelum.app.QrScanActivity", |env, class| {
        let object = env
            .call_static_method(
                class,
                ::jni::jni_str!("open"),
                ::jni::jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        Ok((!object.is_null()).then(|| jni::get_string(env, &object)))
    })
    .map_err(|e| {
        log::warn!("opening the QR scanner: {e}");
        "The camera does not open".to_owned()
    })?;
    failed.map_or(Ok(()), Err)
}

/// Called by `im.caelum.app.QrScanActivity` on its camera thread
/// with a frame's brightness. Answers the code's bytes, or null.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_QrScanActivity_decode<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    luma: JByteArray<'local>,
    width: ::jni::sys::jint,
    height: ::jni::sys::jint,
    stride: ::jni::sys::jint,
) -> JByteArray<'local> {
    env.with_env(|env| -> ::jni::errors::Result<_> {
        let luma = env.convert_byte_array(&luma)?;
        let size = |n: ::jni::sys::jint| usize::try_from(n).unwrap_or(0);
        match caelum_image::qr::read(&luma, size(width), size(height), size(stride)) {
            Some(code) => env.byte_array_from_slice(&code),
            None => Ok(JByteArray::null()),
        }
    })
    .resolve::<::jni::errors::LogErrorAndDefault>()
}

/// Called by `im.caelum.app.QrScanActivity` once per opening with
/// the code it read, or null when the user left without one.
#[unsafe(no_mangle)]
extern "system" fn Java_im_caelum_app_QrScanActivity_scanned<'local>(
    mut env: ::jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    code: JByteArray<'local>,
) {
    let code = env
        .with_env(|env| -> ::jni::errors::Result<_> {
            if code.is_null() {
                return Ok(None);
            }
            env.convert_byte_array(&code).map(Some)
        })
        .resolve::<::jni::errors::LogErrorAndDefault>();
    if let Some(sender) = SCANNED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        sender.try_send(code).ok();
    }
}
