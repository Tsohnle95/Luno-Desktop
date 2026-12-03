#!/bin/bash
# Assemble a DEVELOPMENT .app for the native Slint shell.
#
# This is not the release pipeline: it bundles the release binary, the pinned
# managed media binaries, an icon and an Info.plist so the native app can be
# launched from Finder during the migration. It deliberately uses a DISTINCT
# bundle identifier (`com.ty.luno.native`) so it coexists with the Tauri app;
# the `com.ty.luno` handover belongs to the Phase 6 cutover.
set -euo pipefail

ALLOW_MISSING_BINARIES=0
for argument in "$@"; do
  case "$argument" in
    --allow-missing-binaries) ALLOW_MISSING_BINARIES=1 ;;
    *) echo "unknown argument: $argument" >&2; exit 2 ;;
  esac
done

REPO="$(cd "$(dirname "$0")/.." && pwd)"
APP="$REPO/dist-native/Luno Native.app"
BINARY="$REPO/apps/luno-native/target/release/luno-native"
IDENTIFIER="${LUNO_NATIVE_BUNDLE_ID:-com.ty.luno.native}"
VERSION="${LUNO_NATIVE_VERSION:-0.1.0}"

export PATH="${HOME}/.cargo/bin:${PATH}"
if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo is not available; install the Rust toolchain first." >&2
  exit 1
fi

echo "Building the native shell (release)…"
cargo build --release --manifest-path "$REPO/apps/luno-native/Cargo.toml"
echo "Building the native download helper (release)…"
cargo build --release --manifest-path "$REPO/crates/luno-download-helper/Cargo.toml"
test -x "$BINARY"

echo "Assembling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/bin"
cp "$BINARY" "$APP/Contents/MacOS/Luno Native"
cp "$REPO/src-tauri/icons/icon.icns" "$APP/Contents/Resources/AppIcon.icns"
for name in ffmpeg ffprobe yt-dlp; do
  if [ -f "$REPO/src-tauri/resources/bin/$name" ]; then
    cp -p "$REPO/src-tauri/resources/bin/$name" "$APP/Contents/Resources/bin/$name"
  elif [ "$ALLOW_MISSING_BINARIES" -eq 1 ]; then
    echo "warning: $name is not provisioned; the bundle ships without it" >&2
  else
    echo "missing managed binary: $REPO/src-tauri/resources/bin/$name (run release/provision.sh)" >&2
    exit 1
  fi
done
# The native helper replaces the POSIX shell script (Windows/Linux parity).
cp "$REPO/crates/luno-download-helper/target/release/luno-download-helper" "$APP/Contents/Resources/bin/luno-download-helper"
if [ -d "$REPO/src-tauri/resources/bin/luno-ytdlp-worker" ]; then
  cp -R "$REPO/src-tauri/resources/bin/luno-ytdlp-worker" "$APP/Contents/Resources/bin/"
elif [ "$ALLOW_MISSING_BINARIES" -eq 1 ]; then
  echo "warning: ytdlp worker is not provisioned; the bundle ships without it" >&2
else
  echo "missing managed worker: src-tauri/resources/bin/luno-ytdlp-worker" >&2
  exit 1
fi
printf 'APPL????' > "$APP/Contents/PkgInfo"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>Luno Native</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleIdentifier</key><string>${IDENTIFIER}</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Luno Native</string>
  <key>CFBundleDisplayName</key><string>Luno Native</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

plutil -lint "$APP/Contents/Info.plist" >/dev/null
echo "Signing (ad-hoc)…"
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP"

echo "Bundle ready: $APP"
echo "Smoke check (headless):"
SMOKE_LOG="$REPO/dist-native/smoke.log"
LUNO_PREVIEW_DIR="${LUNO_PREVIEW_DIR:-$REPO/dist-native/previews}" \
LUNO_VIDEO_DIR="${LUNO_VIDEO_DIR:-$REPO/dist-native/videos}" \
  LUNO_SKIP_SINGLE_INSTANCE=1 "$APP/Contents/MacOS/Luno Native" --self-check >"$SMOKE_LOG" 2>&1
head -3 "$SMOKE_LOG"
grep -q "self-check ok" "$SMOKE_LOG"
