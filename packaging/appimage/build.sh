#!/usr/bin/env bash
# Build an AppImage: target/Accord-x86_64.AppImage.
# Needs linuxdeploy (https://github.com/linuxdeploy/linuxdeploy/releases) on PATH or in
# $LINUXDEPLOY. GStreamer (video) and ALSA (sound) come from the system rather than the
# AppImage: they need the system's plugins and sound setup to work anyway.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
linuxdeploy="${LINUXDEPLOY:-linuxdeploy}"
# No FUSE (containers, CI): run linuxdeploy from its extracted image.
export APPIMAGE_EXTRACT_AND_RUN=1

cargo build --release -p accord-app
rm -rf target/AppDir
"$linuxdeploy" --appdir target/AppDir \
  --executable target/release/accord \
  --desktop-file packaging/linux/dev.accord.Accord.desktop \
  --icon-file crates/accord-app/assets/logo/png/accord-app-icon-256.png \
  --icon-filename dev.accord.Accord \
  --exclude-library 'libgst*' \
  --exclude-library 'libasound*' \
  --output appimage
mv -f Accord*.AppImage target/Accord-x86_64.AppImage
echo "Built target/Accord-x86_64.AppImage"
