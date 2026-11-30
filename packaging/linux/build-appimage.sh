#!/usr/bin/env bash
# Package target/release/{open-nexys,open-nexys-gui} as an AppImage.
# Usage: packaging/linux/build-appimage.sh <version> [tools-dir]
# tools-dir: output of packaging/tools/bundle-tools.sh linux-x64, shipped as usr/bin/tools.
set -euo pipefail
VERSION="${1:?usage: build-appimage.sh <version> [tools-dir]}"
TOOLS="${2:-}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DIST="$ROOT/dist"
APPDIR="$DIST/AppDir"
# Keep the downloaded tool out of dist/ so it is not published with the release.
TOOL="$ROOT/target/appimagetool-x86_64.AppImage"

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/scalable/apps"
install -m755 "$ROOT/target/release/open-nexys" "$ROOT/target/release/open-nexys-gui" "$APPDIR/usr/bin/"
install -m755 "$ROOT/packaging/linux/AppRun" "$APPDIR/AppRun"
install -m644 "$ROOT/packaging/linux/open-nexys.desktop" "$APPDIR/open-nexys.desktop"
install -m644 "$ROOT/packaging/linux/open-nexys.desktop" "$APPDIR/usr/share/applications/"
install -m644 "$ROOT/assets/icon.svg" "$APPDIR/open-nexys.svg"
install -m644 "$ROOT/assets/icon.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/open-nexys.svg"
ln -sf open-nexys.svg "$APPDIR/.DirIcon"
if [ -n "$TOOLS" ]; then
  cp -a "$TOOLS" "$APPDIR/usr/bin/tools"
fi

if [ ! -x "$TOOL" ]; then
  curl -fsSL -o "$TOOL" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$TOOL"
fi
# --appimage-extract-and-run: CI runners have no FUSE.
ARCH=x86_64 "$TOOL" --appimage-extract-and-run "$APPDIR" "$DIST/Open_Nexys-$VERSION-x86_64.AppImage"
echo "built $DIST/Open_Nexys-$VERSION-x86_64.AppImage"
