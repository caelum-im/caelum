// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! One EditText on the Android UI thread serves successive GPUI fields.

use std::ffi::c_void;
use std::sync::Mutex;

use ::jni::objects::{JIntArray, JObject, JValue};
use caelum_ui::ime::{Buffer, Edit, EditMenu, EditMenuAction, Field};
use caelum_ui::magnifier::Magnified;
use caelum_ui::select_handles::HandlePicture;
use gpui_mobile::android::jni;

static CONNECTION: Mutex<(i64, Option<async_channel::Sender<Edit>>)> = Mutex::new((0, None));

pub fn connect(buffer: &Buffer, kind: Field, multiline: bool) -> async_channel::Receiver<Edit> {
    let (tx, rx) = async_channel::unbounded();
    let id = {
        let mut connection = CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
        connection.0 += 1;
        connection.1 = Some(tx);
        connection.0
    };
    let result = jni::with_env(|env| {
        let activity = jni::activity(env)?;
        let text = env.new_string(&buffer.text).map_err(|e| e.to_string())?;
        env.call_method(
            &activity,
            ::jni::jni_str!("caelumSetEditor"),
            ::jni::jni_sig!("(JLjava/lang/String;IIIZ)V"),
            &[
                JValue::Long(id),
                JValue::Object(&text),
                JValue::Int(buffer.anchor as i32),
                JValue::Int(buffer.caret as i32),
                JValue::Int(match kind {
                    Field::Prose => 0,
                    Field::Address => 1,
                    Field::Secret => 2,
                }),
                JValue::Bool(multiline),
            ],
        )
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        Ok(())
    });
    if let Err(e) = result {
        log::warn!("connecting keyboard: {e}");
    }
    rx
}

/// Whoever hears what is picked in the menu that was shown last.
static MENU: Mutex<Option<async_channel::Sender<EditMenuAction>>> = Mutex::new(None);

pub fn show_edit_menu(menu: Option<EditMenu>) {
    let result = jni::with_env(|env| {
        let activity = jni::activity(env)?;
        let called = match &menu {
            Some(menu) => {
                *MENU.lock().unwrap_or_else(|e| e.into_inner()) = Some(menu.picked.clone());
                let at = menu.bounds;
                env.call_method(
                    &activity,
                    ::jni::jni_str!("caelumShowEditMenu"),
                    ::jni::jni_sig!("(IIIIZZ)V"),
                    &[
                        JValue::Int(at.left().floor() as i32),
                        JValue::Int(at.top().floor() as i32),
                        JValue::Int(at.right().ceil() as i32),
                        JValue::Int(at.bottom().ceil() as i32),
                        JValue::Bool(menu.copy),
                        JValue::Bool(menu.select_all),
                    ],
                )
            }
            None => env.call_method(
                &activity,
                ::jni::jni_str!("caelumHideEditMenu"),
                ::jni::jni_sig!("()V"),
                &[],
            ),
        };
        called.map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        Ok(())
    });
    if let Err(e) = result {
        log::warn!("showing the edit menu: {e}");
    }
}

pub fn magnify(at: Option<Magnified>) {
    let result = jni::with_env(|env| {
        let activity = jni::activity(env)?;
        let called = match at {
            Some(at) => env.call_method(
                &activity,
                ::jni::jni_str!("caelumMagnify"),
                ::jni::jni_sig!("(FFI)V"),
                &[
                    JValue::Float(at.center.x),
                    JValue::Float(at.center.y),
                    JValue::Int(at.line_height.round() as i32),
                ],
            ),
            None => env.call_method(
                &activity,
                ::jni::jni_str!("caelumHideMagnifier"),
                ::jni::jni_sig!("()V"),
                &[],
            ),
        };
        called.map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        Ok(())
    });
    if let Err(e) = result {
        log::warn!("magnifying text: {e}");
    }
}

/// The handles that Android's own text fields have in this app's theme.
pub fn draw_select_handles(color: u32) -> Option<[HandlePicture; 2]> {
    let draw = |start| {
        jni::with_env(|env| {
            let activity = jni::activity(env)?;
            draw_select_handle(env, &activity, start, color).map_err(|e| {
                env.exception_clear();
                e.to_string()
            })
        })
        .inspect_err(|e| log::warn!("drawing a selection handle: {e}"))
        .ok()
        .flatten()
    };
    Some([draw(true)?, draw(false)?])
}

fn draw_select_handle(
    env: &mut ::jni::Env,
    activity: &JObject,
    start: bool,
    color: u32,
) -> ::jni::errors::Result<Option<HandlePicture>> {
    let drawn = env
        .call_method(
            activity,
            ::jni::jni_str!("caelumSelectHandle"),
            ::jni::jni_sig!("(ZI)[I"),
            &[
                JValue::Bool(start),
                JValue::Int((color | 0xff00_0000) as i32),
            ],
        )?
        .l()?;
    if drawn.is_null() {
        return Ok(None);
    }
    let drawn = env.cast_local::<JIntArray>(drawn)?;
    let mut values = vec![0i32; drawn.len(env)?];
    drawn.get_region(env, 0, &mut values)?;
    // The width, then the pixels as 0xAARRGGBB.
    let Some((&width, pixels)) = values.split_first().filter(|(width, _)| **width > 0) else {
        return Ok(None);
    };
    Ok(Some(HandlePicture {
        width: width as u32,
        height: (pixels.len() / width as usize) as u32,
        bgra: pixels.iter().flat_map(|p| p.to_le_bytes()).collect(),
    }))
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeEditMenu(
    _env: *mut c_void,
    _class: *mut c_void,
    action: i32,
) {
    let action = match action {
        0 => EditMenuAction::Cut,
        1 => EditMenuAction::Copy,
        2 => EditMenuAction::Paste,
        3 => EditMenuAction::SelectAll,
        _ => EditMenuAction::Closed,
    };
    if let Some(picked) = &*MENU.lock().unwrap_or_else(|e| e.into_inner()) {
        picked.try_send(action).ok();
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeEditorChanged(
    _env: *mut c_void,
    _class: *mut c_void,
    id: i64,
    text: *mut c_void,
    anchor: i32,
    caret: i32,
    start: i32,
    end: i32,
    enter: bool,
) {
    let connection = CONNECTION.lock().unwrap_or_else(|e| e.into_inner());
    let (current, Some(tx)) = &*connection else {
        return;
    };
    if id != *current {
        return;
    }
    let text = jni::with_env(|env| {
        // SAFETY: the Java String is a local reference valid for this call.
        let text = unsafe { JObject::from_raw(env, text as ::jni::sys::jobject) };
        Ok(jni::get_string(env, &text))
    });
    if let Ok(text) = text {
        tx.try_send(Edit {
            buffer: Buffer {
                text,
                anchor: anchor.max(0) as usize,
                caret: caret.max(0) as usize,
            },
            composing: (start >= 0 && end > start).then_some(start as usize..end as usize),
            enter,
        })
        .ok();
    }
}
