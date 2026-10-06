#!/usr/bin/env bash
# Build an AppImage (untested). Needs linuxdeploy on PATH:
#   https://github.com/linuxdeploy/linuxdeploy/releases
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
cargo build --release -p accord-app
rm -rf AppDir
linuxdeploy --appdir AppDir \
  --executable target/release/accord \
  --desktop-file packaging/linux/dev.accord.Accord.desktop \
  --icon-file crates/accord-app/assets/logo/accord-icon.svg \
  --output appimage
