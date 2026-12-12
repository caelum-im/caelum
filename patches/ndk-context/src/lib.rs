//! Provides a stable api to rust crates for interfacing with the Android platform. It is
//! initialized by the runtime, usually [__android-activity__](https://crates.io/crates/android-activity),
//! but could also be initialized by Java or Kotlin code when embedding in an existing Android
//! project.
//!
//! Conflux patch: the context is kept behind a lock and may be set more than once (the last
//! one wins), so code that runs without an activity can set it before an activity does.
use std::ffi::c_void;
use std::sync::RwLock;

static ANDROID_CONTEXT: RwLock<Option<AndroidContext>> = RwLock::new(None);

/// [`AndroidContext`] provides the pointers required to interface with the jni on Android
/// platforms.
#[derive(Clone, Copy, Debug)]
pub struct AndroidContext {
    java_vm: *mut c_void,
    context_jobject: *mut c_void,
}

// The pointers are a `JavaVM` and a JNI global reference, both usable from any thread.
unsafe impl Send for AndroidContext {}
unsafe impl Sync for AndroidContext {}

impl AndroidContext {
    /// A handle to the `JavaVM` object.
    pub fn vm(self) -> *mut c_void {
        self.java_vm
    }

    /// A handle to an [android.content.Context](https://developer.android.com/reference/android/content/Context).
    /// In most cases this will be a ptr to an `Activity` or the `Application`, but this isn't
    /// guaranteed.
    pub fn context(self) -> *mut c_void {
        self.context_jobject
    }
}

/// Main entry point to this crate. Returns an [`AndroidContext`].
pub fn android_context() -> AndroidContext {
    ANDROID_CONTEXT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .expect("android context was not initialized")
}

/// Initializes the [`AndroidContext`], replacing one set before.
///
/// # Safety
///
/// The pointers must be valid for as long as the context is in use: a `JavaVM` and a JNI global
/// reference to a `Context` that is never deleted.
pub unsafe fn initialize_android_context(java_vm: *mut c_void, context_jobject: *mut c_void) {
    *ANDROID_CONTEXT.write().unwrap_or_else(|e| e.into_inner()) = Some(AndroidContext {
        java_vm,
        context_jobject,
    });
}

/// Removes the [`AndroidContext`].
///
/// # Safety
///
/// Nothing may use the context afterwards, until it is initialized again.
pub unsafe fn release_android_context() {
    ANDROID_CONTEXT.write().unwrap_or_else(|e| e.into_inner()).take();
}
