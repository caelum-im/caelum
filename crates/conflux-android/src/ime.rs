//! One EditText on the Android UI thread serves successive GPUI fields.

use std::ffi::c_void;
use std::sync::Mutex;

use ::jni::objects::{JObject, JValue};
use conflux_ui::ime::{Buffer, Edit, Field};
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
            ::jni::jni_str!("confluxSetEditor"),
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
