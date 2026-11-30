#!/bin/bash
# Assemble portable native-shell layouts for macOS/Windows/Linux.
#
# macOS delegates to package-native-app.sh (a real .app). Windows and Linux get
# a portable folder: the release binary plus an optional `bin/` directory of
# managed media binaries and a README. Per-platform managed binaries are NOT
# provisioned yet (release/desktop-binaries.json pins macOS only), so this
# script refuses to copy the macOS binaries onto another platform unless an
# explicit --bin-dir says the caller knows what it is shipping.
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="${HOME}/.cargo/bin:${PATH}"
VERSION="${LUNO_NATIVE_VERSION:-0.1.0}"
PLATFORM=""
BIN_DIR=""
BINARY=""
HELPER=""

usage() { echo "usage: $0 [--platform macos|windows|linux] [--bin-dir DIR] [--binary PATH] [--version V]" >&2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --platform) PLATFORM="$2"; shift 2 ;;
    --bin-dir) BIN_DIR="$2"; shift 2 ;;
    --binary) BINARY="$2"; shift 2 ;;
    --helper) HELPER="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage; exit 2 ;;
  esac
done

if [ -z "$PLATFORM" ]; then
  case "$(uname -s)" in
    Darwin) PLATFORM=macos ;;
    Linux) PLATFORM=linux ;;
    MINGW*|MSYS*|CYGWIN*) PLATFORM=windows ;;
    *) echo "unsupported host; pass --platform" >&2; exit 1 ;;
  esac
fi

if [ "$PLATFORM" = "macos" ]; then
  exec "$REPO/scripts/package-native-app.sh"
fi

if [ -z "$BINARY" ]; then
  BINARY="$REPO/apps/luno-native/target/release/luno-native"
  [ "$PLATFORM" = "windows" ] && BINARY="$BINARY.exe"
fi
test -x "$BINARY" || { echo "release binary missing: $BINARY (build it first)" >&2; exit 1; }

DIST="$REPO/dist-native/luno-native-$VERSION-$PLATFORM-x86_64"
rm -rf "$DIST"
mkdir -p "$DIST/bin"
cp "$BINARY" "$DIST/luno-native$([ "$PLATFORM" = windows ] && echo .exe)"
if [ -n "$HELPER" ]; then
  test -f "$HELPER" || { echo "helper binary missing: $HELPER" >&2; exit 1; }
  cp "$HELPER" "$DIST/bin/luno-download-helper$([ "$PLATFORM" = windows ] && echo .exe)"
fi
if [ -n "$BIN_DIR" ]; then
  BIN_DIR_ABS="$(cd "$BIN_DIR" && pwd)"
  if [ "$BIN_DIR_ABS" = "$REPO/src-tauri/resources/bin" ]; then
    echo "refusing to copy the pinned macOS binaries onto $PLATFORM; pass --bin-dir with platform binaries" >&2
    exit 1
  fi
  echo "Verifying $BIN_DIR_ABS against the pinned $PLATFORM manifest…"
  "$REPO/scripts/verify-native-binaries.sh" --platform "$PLATFORM" --bin-dir "$BIN_DIR_ABS"
  for name in ffmpeg ffprobe yt-dlp luno-download-helper; do
    source_file="$BIN_DIR_ABS/$name"
    [ "$PLATFORM" = "windows" ] && source_file="$source_file.exe"
    if [ -f "$source_file" ]; then
      cp -p "$source_file" "$DIST/bin/"
    fi
  done
fi

if [ "$PLATFORM" = "linux" ]; then
  cat > "$DIST/luno-native.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Luno
Comment=Music library, playback and downloads
Exec=luno-native
Icon=luno-native
Terminal=false
Categories=AudioVideo;Audio;Player;
DESKTOP
fi

cat > "$DIST/README.txt" <<README
Luno Native $VERSION ($PLATFORM, development artifact)

Run: ./luno-native[.exe] --self-check     (headless library/engine check)
     ./luno-native[.exe]                  (GUI)

The shell looks for managed media binaries in ./bin/ (luno-download-helper,
yt-dlp, ffmpeg, ffprobe) or at LUNO_BIN_DIR. This development artifact ships
without them on Windows/Linux until per-platform pinned binaries are
provisioned; playback of local files works, downloads and previews need them.

Not signed or notarized. See docs/decisions/native-shell-cutover.md.
README

echo "Portable layout ready: $DIST"
find "$DIST" -maxdepth 2 -type f | sed "s|$REPO/||"
