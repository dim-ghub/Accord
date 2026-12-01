#!/bin/bash
# Type-check the Android build in an environment without the Android SDK/NDK (CI sandboxes).
#
#   Rust:  cargo check --target aarch64-linux-android -p accord-android, with C build scripts
#          compiled against an aarch64 *glibc* sysroot (nothing is linked in check mode).
#          Needs: rustup target aarch64-linux-android, clang, llvm-ar, cmake, ninja,
#          and apt packages libc6-dev-arm64-cross libstdc++-13-dev-arm64-cross.
#   Java:  javac against Robolectric's android-all jar (the API 35 framework, from Maven
#          Central) plus stubs for the few AndroidX classes used.
#
# Usage: packaging/android/dev/check-without-ndk.sh [rust|java]   (default: both)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
WORK="$ROOT/target/android-check"
mkdir -p "$WORK/bin" "$WORK/jars" "$WORK/classes" "$WORK/stubs-out"

rust_check() {
  local cc="$WORK/bin/aarch64-linux-android-clang"
  for tool in clang clang++; do
    local out="$WORK/bin/aarch64-linux-android-$tool"
    cat > "$out" <<EOS
#!/bin/bash
args=()
for a in "\$@"; do case "\$a" in --target=*|-target) ;; *) args+=("\$a");; esac; done
exec $tool --target=aarch64-linux-gnu --sysroot=/usr/aarch64-linux-gnu -isystem /usr/aarch64-linux-gnu/include -D_GNU_SOURCE "\${args[@]}"
EOS
    chmod +x "$out"
  done
  cat > "$WORK/toolchain.cmake" <<EOS
set(CMAKE_SYSTEM_NAME Linux)
set(CMAKE_SYSTEM_PROCESSOR aarch64)
set(CMAKE_C_COMPILER $WORK/bin/aarch64-linux-android-clang)
set(CMAKE_CXX_COMPILER $WORK/bin/aarch64-linux-android-clang++)
set(CMAKE_AR $(command -v llvm-ar))
set(CMAKE_FIND_ROOT_PATH /usr/aarch64-linux-gnu)
EOS
  (cd "$ROOT" && PATH="$WORK/bin:$PATH" \
    CC_aarch64_linux_android="$cc" CXX_aarch64_linux_android="$cc++" \
    AR_aarch64_linux_android="$(command -v llvm-ar)" \
    CMAKE_TOOLCHAIN_FILE_aarch64_linux_android="$WORK/toolchain.cmake" \
    cargo check --target aarch64-linux-android -p accord-android)
}

java_check() {
  local all="$WORK/jars/android-all.jar"
  if [ ! -f "$all" ]; then
    curl -sSfo "$all" \
      https://repo1.maven.org/maven2/org/robolectric/android-all/15-robolectric-14663667-2/android-all-15-robolectric-14663667-2.jar
  fi
  mkdir -p "$WORK/stubs/androidx/core/splashscreen"
  cat > "$WORK/stubs/androidx/core/splashscreen/SplashScreen.java" <<'EOS'
package androidx.core.splashscreen;
public class SplashScreen {
    public interface KeepOnScreenCondition { boolean shouldKeepOnScreen(); }
    public static SplashScreen installSplashScreen(android.app.Activity a) { return new SplashScreen(); }
    public void setKeepOnScreenCondition(KeepOnScreenCondition c) {}
}
EOS
  javac -nowarn -d "$WORK/stubs-out" -cp "$all" $(find "$WORK/stubs" -name '*.java')
  javac -nowarn -Xlint:none -d "$WORK/classes" -cp "$all:$WORK/stubs-out" \
    $(find "$ROOT/packaging/android/app/src/main/java" -name '*.java')
  echo "Java sources type-check against API 35."
}

case "${1:-both}" in
  rust) rust_check ;;
  java) java_check ;;
  *) rust_check; java_check ;;
esac
