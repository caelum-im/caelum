#!/usr/bin/env bash
# Builds the Rust library with cargo-ndk and packages it into an APK.
#
#   scripts/build-android.sh            # debug APK, arm64 + x86_64 (emulator)
#   scripts/build-android.sh --release  # release APK (unsigned)
#
# ANDROID_TARGETS overrides the ABIs, e.g. ANDROID_TARGETS=arm64-v8a.
#
# Needs: rustup targets aarch64-linux-android and x86_64-linux-android,
# cargo-ndk, the Android SDK (ANDROID_HOME) with an NDK (ANDROID_NDK_HOME or
# the newest under $ANDROID_HOME/ndk), and JDK 17+.
set -euo pipefail
cd "$(dirname "$0")/.."

profile=debug
cargo_flags=(--profile android-dev)
gradle_task=assembleDebug
if [[ "${1:-}" == "--release" ]]; then
    profile=release
    cargo_flags=(--release)
    gradle_task=assembleRelease
fi

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
    ANDROID_NDK_HOME="$(ls -d "$ANDROID_HOME"/ndk/* 2>/dev/null | sort -V | tail -1)"
    export ANDROID_NDK_HOME
fi
echo "SDK: $ANDROID_HOME"
echo "NDK: $ANDROID_NDK_HOME"

jni_libs=android/app/src/main/jniLibs
rm -rf "$jni_libs"
# -P 26 links against the minSdk API level so the library loads on Android 8+.
targets=()
for abi in ${ANDROID_TARGETS:-arm64-v8a x86_64}; do
    targets+=(-t "$abi")
done
cargo ndk "${targets[@]}" -P 26 -o "$jni_libs" \
    build -p conflux-android "${cargo_flags[@]}"
# gpui-mobile also builds its own cdylib; the app only loads ours.
find "$jni_libs" -name '*.so' ! -name 'libconflux_android.so' -delete

echo "sdk.dir=$ANDROID_HOME" > android/local.properties
# clean: Gradle keeps stale merged libraries when jniLibs is rebuilt.
(cd android && ./gradlew --no-daemon clean "$gradle_task")

apk_dir=android/app/build/outputs/apk/$profile
echo
echo "APK: $(ls "$apk_dir"/*.apk)"
