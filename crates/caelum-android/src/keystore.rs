// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Seals the secrets file with a key in the Android Keystore, through
//! `im.caelum.app.SecretBox`.

use anyhow::{Result, anyhow};
use caelum_core::SecretSealer;
use gpui_mobile::android::jni as host;
use jni::objects::{JByteArray, JValue};
use jni::strings::JNIStr;

pub struct KeystoreSealer;

impl SecretSealer for KeystoreSealer {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        call(jni::jni_str!("seal"), plain).map_err(|e| anyhow!("Keystore seal: {e}"))
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        call(jni::jni_str!("open"), sealed).map_err(|e| anyhow!("Keystore open: {e}"))
    }
}

/// Calls `SecretBox.<method>(byte[]): byte[]`, which returns null on failure
/// after logging the Java exception.
fn call(method: &JNIStr, input: &[u8]) -> Result<Vec<u8>, String> {
    host::with_env(|env| {
        let class = host::find_app_class(env, "im.caelum.app.SecretBox")?;
        let input = env
            .byte_array_from_slice(input)
            .map_err(|e| e.to_string())?;
        let output = env
            .call_static_method(
                &class,
                method,
                jni::jni_sig!("([B)[B"),
                &[JValue::Object(&input)],
            )
            .and_then(|value| value.l())
            .map_err(|e| {
                env.exception_describe();
                env.exception_clear();
                e.to_string()
            })?;
        if output.is_null() {
            return Err("failed; see the SecretBox log".into());
        }
        // SAFETY: SecretBox's methods return byte[], and this is the only
        // wrapper for the local reference.
        let output = unsafe { JByteArray::from_raw(env, output.into_raw()) };
        env.convert_byte_array(&output).map_err(|e| e.to_string())
    })
}
