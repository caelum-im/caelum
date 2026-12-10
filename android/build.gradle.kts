// Packages the Rust library built by cargo-ndk (see scripts/build-android.sh)
// into an APK hosted by a NativeActivity.
plugins {
    id("com.android.application") version "9.1.0" apply false
}
