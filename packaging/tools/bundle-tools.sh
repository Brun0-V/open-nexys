#!/usr/bin/env bash
# Build the trimmed tool bundle shipped with releases: only what Open Nexys runs
# (Yosys + ABC, GHDL, openFPGALoader) and the libraries they need, taken from pinned
# upstream releases. The result goes in a `tools` folder next to the open-nexys executables.
#
# Usage: packaging/tools/bundle-tools.sh <linux-x64|windows-x64> <out-dir>
# Needs: curl, tar, unzip, objdump (binutils), gcc (Linux bundle). Downloads are cached in target/tool-cache.
#
# To update: bump the pins below, run this script for both platforms, and build a project
# with each result (CI runs `open-nexys build examples/blinky` against it).
set -euo pipefail

# OSS CAD Suite keeps about a year of nightly releases; bump this when the pinned one is gone.
OSS_DATE=2026-11-29
GHDL_VERSION=6.1.0

PLATFORM="${1:?usage: bundle-tools.sh <linux-x64|windows-x64> <out-dir>}"
OUT="${2:?usage: bundle-tools.sh <linux-x64|windows-x64> <out-dir>}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CACHE="$ROOT/target/tool-cache"
mkdir -p "$CACHE"

fetch() { # url file
  if [ ! -s "$CACHE/$2" ]; then
    echo "downloading $1"
    curl -fL --retry 3 -o "$CACHE/$2.part" "$1"
    mv "$CACHE/$2.part" "$CACHE/$2"
  fi
}

OSS_TAG="${OSS_DATE//-/}"
OSS_FILE="oss-cad-suite-$PLATFORM-$OSS_TAG.tgz"
fetch "https://github.com/YosysHQ/oss-cad-suite-build/releases/download/$OSS_DATE/$OSS_FILE" "$OSS_FILE"
SRC="$CACHE/$PLATFORM-$OSS_TAG/oss-cad-suite"
if [ ! -d "$SRC" ]; then
  mkdir -p "$CACHE/$PLATFORM-$OSS_TAG"
  tar -xzf "$CACHE/$OSS_FILE" -C "$CACHE/$PLATFORM-$OSS_TAG"
fi

rm -rf "$OUT"
mkdir -p "$OUT/bin" "$OUT/share" "$OUT/licenses"
cp -r "$SRC/share/yosys" "$OUT/share/"
rm -rf "$OUT/share/yosys/plugins"
mkdir -p "$OUT/share/yosys/plugins"

licenses() { # the suite's license files for these packages
  for pkg in "$@"; do
    if [ -f "$SRC/license/LICENSE.$pkg" ]; then cp "$SRC/license/LICENSE.$pkg" "$OUT/licenses/"; fi
  done
}

case "$PLATFORM" in
linux-*)
  # The suite's bin/ entries are wrappers that run libexec/<tool> with the bundled
  # dynamic loader and libraries, so the tools do not depend on the host's glibc.
  mkdir -p "$OUT/libexec" "$OUT/lib"
  for t in yosys yosys-abc openFPGALoader; do
    cp "$SRC/bin/$t" "$OUT/bin/"
    cp "$SRC/libexec/$t" "$OUT/libexec/"
  done
  # VHDL goes through Yosys' GHDL plugin; libghdl reads the VHDL standard libraries.
  cp "$SRC/share/yosys/plugins/ghdl.so" "$OUT/share/yosys/plugins/"
  cp -r "$SRC/lib/ghdl" "$OUT/lib/"
  rm -rf "$OUT/lib/ghdl/vendors"
  # Yosys looks for yosys-abc next to the executable it sees, which is the loader in lib/.
  ln -s ../bin/yosys-abc "$OUT/lib/yosys-abc"
  cp "$SRC/lib/ld-linux-x86-64.so.2" "$OUT/lib/"
  # Shared libraries the tools need, resolved with the suite's own loader.
  for elf in "$OUT"/libexec/* "$OUT/share/yosys/plugins/ghdl.so"; do
    "$SRC/lib/ld-linux-x86-64.so.2" --inhibit-cache --library-path "$SRC/lib" --list "$elf" |
      awk '$2 == "=>" { print $3 }'
  done | sort -u | while read -r lib; do
    case "$lib" in "$SRC/lib/"*) cp -L "$lib" "$OUT/lib/" ;; esac
  done
  # Yosys asks how many processors there are ~90,000 times per design, and glibc reads a
  # file each time (in LXC containers, 12 of a 15 s synthesis). Preload an answer it keeps.
  gcc -shared -fPIC -O2 -Wall -Werror -o "$OUT/lib/nprocs.so" "$ROOT/packaging/tools/nprocs.c"
  sed -i 's|--library-path "$release_topdir_abs"/lib |&--preload "$release_topdir_abs"/lib/nprocs.so |' "$OUT/bin/yosys"
  grep -q -- '--preload' "$OUT/bin/yosys" || { echo "the suite's yosys wrapper has changed" >&2; exit 1; }
  licenses yosys ghdl ghdl-yosys-plugin openfpgaloader libftdi libusb
  # Simulation needs a standalone GHDL. The suite's is an LLVM build, which links every
  # testbench with gcc; the mcode build runs it in memory. It wants glibc 2.38, so like the
  # suite's tools it runs through the bundled loader and libraries.
  GHDL_FILE="ghdl-mcode-$GHDL_VERSION-ubuntu24.04-x86_64.tar.gz"
  fetch "https://github.com/ghdl/ghdl/releases/download/v$GHDL_VERSION/$GHDL_FILE" "$GHDL_FILE"
  mkdir -p "$OUT/ghdl/bin" "$OUT/ghdl/libexec" "$OUT/ghdl/lib"
  tar -xzf "$CACHE/$GHDL_FILE" -C "$OUT/ghdl" --strip-components=1 --wildcards '*/bin/ghdl' '*/lib/ghdl'
  mv "$OUT/ghdl/bin/ghdl" "$OUT/ghdl/libexec/ghdl"
  rm -rf "$OUT/ghdl/lib/ghdl/vendors" "$OUT/ghdl/lib/ghdl/bash_toolbox.sh"
  "$SRC/lib/ld-linux-x86-64.so.2" --inhibit-cache --library-path "$SRC/lib" --list "$OUT/ghdl/libexec/ghdl" |
    awk '$2 == "=>" { print $3 }' | while read -r lib; do
    case "$lib" in "$SRC/lib/"*) cp -nL "$lib" "$OUT/lib/" ;; esac
  done
  cat > "$OUT/ghdl/bin/ghdl" <<'EOF'
#!/bin/sh
# GHDL (mcode) through the bundled loader, so it does not depend on the host's glibc.
here="$(cd "$(dirname "$0")/.." && pwd)"
tools="$(dirname "$here")"
GHDL_PREFIX="${GHDL_PREFIX:-$here/lib/ghdl}" exec "$tools/lib/ld-linux-x86-64.so.2" \
  --inhibit-cache --library-path "$tools/lib" "$here/libexec/ghdl" "$@"
EOF
  chmod +x "$OUT/ghdl/bin/ghdl"
  ;;
windows-*)
  for t in yosys yosys-abc openFPGALoader; do cp "$SRC/bin/$t.exe" "$OUT/bin/"; done
  # Yosys names its own folder in UTF-8 but opens files in Windows' code page, so it finds
  # nothing under a path like C:\Users\José. A manifest next to a program that has none inside
  # makes UTF-8 its code page (Windows 10 1903 and later).
  for t in yosys yosys-abc; do cp "$ROOT/packaging/tools/utf8.manifest" "$OUT/bin/$t.exe.manifest"; done
  # DLLs the executables need, recursively. Copied next to them, where Windows looks first.
  # DLLs not in the suite (kernel32, ucrtbase, ...) come with Windows.
  find_dll() { find "$SRC/bin" "$SRC/lib" -maxdepth 1 -iname "$1" -print -quit; }
  todo=("$OUT"/bin/*.exe)
  declare -A seen=()
  while [ ${#todo[@]} -gt 0 ]; do
    f="${todo[0]}"
    todo=("${todo[@]:1}")
    while read -r dll; do
      key="$(echo "$dll" | tr '[:upper:]' '[:lower:]')"
      [ -n "${seen[$key]:-}" ] && continue
      seen[$key]=1
      path="$(find_dll "$dll")"
      if [ -n "$path" ]; then
        cp "$path" "$OUT/bin/"
        todo+=("$OUT/bin/$(basename "$path")")
      fi
    done < <(objdump -p "$f" | awk '/DLL Name:/ { print $3 }')
  done
  # The Windows suite has no GHDL: take the standalone mcode build, in its own folder so
  # its DLLs cannot clash with the suite's. Open Nexys runs it as `ghdl --synth`.
  GHDL_FILE="ghdl-mcode-$GHDL_VERSION-ucrt64.zip"
  fetch "https://github.com/ghdl/ghdl/releases/download/v$GHDL_VERSION/$GHDL_FILE" "$GHDL_FILE"
  mkdir -p "$OUT/ghdl"
  unzip -q "$CACHE/$GHDL_FILE" 'bin/*' 'lib/ghdl/*' -d "$OUT/ghdl"
  rm -rf "$OUT/ghdl/lib/ghdl/vendors" "$OUT/ghdl/bin/ghwdump.exe" "$OUT/ghdl/lib/ghdl/bash_toolbox.sh"
  curl -fsSL -o "$OUT/licenses/ghdl-COPYING.md" \
    "https://raw.githubusercontent.com/ghdl/ghdl/v$GHDL_VERSION/COPYING.md"
  licenses yosys openfpgaloader libftdi libusb
  ;;
*)
  echo "unknown platform $PLATFORM" >&2
  exit 1
  ;;
esac

cat > "$OUT/README.txt" <<EOF
Tools bundled with Open Nexys
=============================

Open Nexys finds these by itself; you don't need to put them on PATH. To use other
versions, set OPEN_NEXYS_YOSYS, OPEN_NEXYS_GHDL or OPEN_NEXYS_OPENFPGALOADER, or
delete this folder and put your own on PATH.

Unmodified binaries from:
  OSS CAD Suite $OSS_DATE   https://github.com/YosysHQ/oss-cad-suite-build/releases/tag/$OSS_DATE
    Yosys, ABC, openFPGALoader$([ "${PLATFORM%%-*}" = linux ] && echo ", GHDL (Yosys plugin)") and the libraries they use
EOF
cat >> "$OUT/README.txt" <<EOF
  GHDL $GHDL_VERSION (mcode)   https://github.com/ghdl/ghdl/releases/tag/v$GHDL_VERSION
EOF
if [ "${PLATFORM%%-*}" = linux ]; then
  cat >> "$OUT/README.txt" <<EOF

Added by Open Nexys: lib/nprocs.so, which the bin/yosys script preloads to make Yosys
faster. Its source is packaging/tools/nprocs.c in the Open Nexys repository.
EOF
fi
if [ "${PLATFORM%%-*}" = windows ]; then
  cat >> "$OUT/README.txt" <<EOF

Added by Open Nexys: bin/yosys.exe.manifest and bin/yosys-abc.exe.manifest, which let them
work in folders with accented letters.
EOF
fi
cat >> "$OUT/README.txt" <<EOF

Their licenses are in licenses/. Source code for each is available from the
projects above (the OSS CAD Suite release page links every package's source).
EOF

du -sh "$OUT"
