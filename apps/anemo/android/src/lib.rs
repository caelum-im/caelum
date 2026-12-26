// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Anemo for Android.
#![cfg(target_os = "android")]

// What Android calls is all in there.
use caelum_android as _;

/// Android calls this as it loads the library, before the activity or a
/// service calls anything else in it.
#[unsafe(no_mangle)]
extern "system" fn JNI_OnLoad(_: *mut core::ffi::c_void, _: *mut core::ffi::c_void) -> i32 {
    caelum_core::start_app(&caelum_core::ANEMO, caelum_matrix::BACKEND);
    caelum_core::set_licenses(include_str!("../../licenses.json"));
    caelum_android::JNI_VERSION
}
