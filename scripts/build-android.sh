#!/usr/bin/env bash
# Builds an app's Rust library with cargo-ndk and packages it into an APK, which
# goes to target/apk/.
#
#   scripts/build-android.sh anemo            # debug APK, arm64 + x86_64 (emulator)
#   scripts/build-android.sh vireo --release  # release APK, signed if android/keystore.properties exists
#
# ANDROID_TARGETS overrides the ABIs, e.g. ANDROID_TARGETS=arm64-v8a.
#
# Needs: rustup targets aarch64-linux-android and x86_64-linux-android,
# cargo-ndk, the Android SDK (ANDROID_HOME) with an NDK (ANDROID_NDK_HOME or
# the newest under $ANDROID_HOME/ndk), JDK 17+ and python3.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/app.sh

profile=debug
cargo_flags=(--profile android-dev)
gradle_task=assemble${name}Debug
if [[ "${1:-}" == "--release" ]]; then
    profile=release
    cargo_flags=(--release)
    gradle_task=assemble${name}Release
fi

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
    ANDROID_NDK_HOME="$(ls -d "$ANDROID_HOME"/ndk/* 2>/dev/null | sort -V | tail -1)"
    export ANDROID_NDK_HOME
fi
echo "SDK: $ANDROID_HOME"
echo "NDK: $ANDROID_NDK_HOME"

jni_libs=android/app/src/$app/jniLibs
rm -rf "$jni_libs"
# -P 26 links against the minSdk API level so the library loads on Android 8+.
targets=()
for abi in ${ANDROID_TARGETS:-arm64-v8a x86_64}; do
    targets+=(-t "$abi")
done
cargo ndk "${targets[@]}" -P 26 -o "$jni_libs" \
    build -p "$app-android" "${cargo_flags[@]}"
# gpui-mobile also builds its own cdylib; the app only loads ours.
find "$jni_libs" -name '*.so' ! -name "lib${app}_android.so" -delete

# Emoji: Android 13+ ships a COLR v1 emoji font that gpui-mobile cannot
# draw, so it loads a bitmap (CBDT) Noto Color Emoji from the APK's assets.
# Download it from upstream gpui-mobile at the pinned rev (the vendored copy in
# patches/gpui-mobile leaves out example/). SIL OFL 1.1; the licence is
# committed next to it.
emoji=android/app/src/main/assets/fonts/NotoColorEmoji.ttf
emoji_sha256=c2f19f6a404baa7da7a710b018c2892d7b51386983ddca146811f76aea0b6861
emoji_url=https://raw.githubusercontent.com/itsbalamurali/gpui-mobile/fc9bd578b6e8966955b5888e8544bb3822b90701/example/android/gradle/app/src/main/assets/fonts/NotoColorEmoji.ttf
if ! echo "$emoji_sha256  $emoji" | sha256sum --check --status 2>/dev/null; then
    curl -fsSL --retry 3 -o "$emoji" "$emoji_url"
    echo "$emoji_sha256  $emoji" | sha256sum --check
fi

echo "sdk.dir=$ANDROID_HOME" > android/local.properties
# clean: Gradle keeps stale merged libraries when jniLibs is rebuilt.
(cd android && ./gradlew --no-daemon clean "$gradle_task")

# Out of the way of the other app's build, which cleans.
apk=target/apk/$app-$profile.apk
mkdir -p target/apk
cp android/app/build/outputs/apk/"$app/$profile"/*.apk "$apk"
echo
echo "APK: $apk"
