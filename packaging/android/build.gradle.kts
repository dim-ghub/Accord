// The APK only packages the native library, which cargo-ndk builds (see build.sh).
plugins {
    id("com.android.application") version "8.13.0" apply false
}
