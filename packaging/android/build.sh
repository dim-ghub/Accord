#!/usr/bin/env bash
# Build the Android app: target/Accord-arm64.apk.
#
# Needs: the Android SDK (ANDROID_HOME) with platform 35 and build-tools, the NDK
# (ANDROID_NDK_HOME), a JDK 17+, `rustup target add aarch64-linux-android` and
# `cargo install cargo-ndk`. Pass --debug for a debug build of the native library. Set
# GRADLE to use an installed Gradle instead of the wrapper.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
profile=release
[[ "${1:-}" == "--debug" ]] && profile=debug

jni="$here/app/src/main/jniLibs"
rm -rf "$jni"
cd "$root"
cargo ndk -t arm64-v8a -P 31 -o "$jni" build -p accord-android $([[ $profile == release ]] && echo --release)
# Only Accord's own library: the others cargo-ndk copies are already linked into it.
find "$jni" -name '*.so' ! -name 'libaccord_android.so' -delete
# Drop symbols and debug info (the exported JNI entry points stay).
strip=$(ls "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin/llvm-strip | head -1)
"$strip" --strip-all "$jni"/*/libaccord_android.so

# Bundle a CBDT NotoColorEmoji.ttf so Android 13+ (COLR v1 system font) renders colour emoji.
emoji_asset="$here/app/src/main/assets/fonts/NotoColorEmoji.ttf"
if [[ ! -f "$emoji_asset" && -f /usr/share/fonts/noto/NotoColorEmoji.ttf ]]; then
    mkdir -p "$(dirname "$emoji_asset")"
    cp /usr/share/fonts/noto/NotoColorEmoji.ttf "$emoji_asset"
fi

cd "$here"
[[ -f local.properties || -z "${ANDROID_HOME:-}" ]] || echo "sdk.dir=$ANDROID_HOME" > local.properties
"${GRADLE:-./gradlew}" --no-daemon -q assembleRelease
mkdir -p "$root/target"
cp app/build/outputs/apk/release/app-release.apk "$root/target/Accord-arm64.apk"
echo "Built target/Accord-arm64.apk"
