#!/bin/sh
set -eu

app=${1:?usage: verify-desktop-bundle.sh '/path/to/Luno Desktop.app'}
root="$app/Contents/Resources"
manifest="$root/desktop-binaries.json"
[ -f "$manifest" ] || { echo "bundle manifest missing: $manifest" >&2; exit 1; }
[ -f "$root/THIRD_PARTY_NOTICES.md" ] || { echo "third-party notices missing" >&2; exit 1; }
# Fail closed when the bundle has no icon at all (bundle.icon unset makes Tauri
# omit CFBundleIconFile and macOS falls back to its generic app icon). This does
# not compare bytes against the master; it guards the wiring regression.
icon_name=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconFile' "$app/Contents/Info.plist" 2>/dev/null || true)
[ -n "$icon_name" ] || { echo "CFBundleIconFile missing from bundle Info.plist" >&2; exit 1; }
case "$icon_name" in *.icns) ;; *) icon_name="$icon_name.icns";; esac
[ -f "$root/$icon_name" ] || { echo "bundle icon missing: $root/$icon_name" >&2; exit 1; }
command -v jq >/dev/null 2>&1 || { echo "jq is required" >&2; exit 2; }
command -v file >/dev/null 2>&1 || { echo "file is required for architecture inspection" >&2; exit 2; }

[ "$(jq -r .platform "$manifest")" = macos ] || { echo "wrong platform manifest" >&2; exit 1; }
for name in ffmpeg ffprobe yt-dlp; do
  binary="$root/bin/$name"
  [ -x "$binary" ] || { echo "non-executable bundled $name" >&2; exit 1; }
  expected=$(jq -r --arg n "$name" '.artifacts[] | select(.name == $n) | .sha256' "$manifest")
  case "$expected" in REPLACE_*|""|null) echo "unreviewed checksum for $name" >&2; exit 1;; esac
  actual=$(shasum -a 256 "$binary" | awk '{print $1}')
  [ "$actual" = "$expected" ] || { echo "checksum mismatch for $name" >&2; exit 1; }
done

for name in ffmpeg ffprobe yt-dlp; do
  binary="$root/bin/$name"
  description=$(file -b "$binary") || { echo "architecture inspection failed for $name" >&2; exit 1; }
  actual_arches=""
  case "$description" in *arm64*) actual_arches="arm64";; esac
  case "$description" in *x86_64*) actual_arches="${actual_arches:+$actual_arches }x86_64";; esac
  [ -n "$actual_arches" ] || { echo "unable to determine architecture for $name: $description" >&2; exit 1; }
  for actual in $actual_arches; do
    normalized=$actual
    [ "$actual" = arm64 ] && normalized=aarch64
    jq -e --arg arch "$normalized" '.architectures | index($arch) != null' "$manifest" >/dev/null || {
      echo "incompatible architecture for $name: $actual" >&2
      exit 1
    }
  done
done

for name in ffmpeg ffprobe yt-dlp; do
  binary="$root/bin/$name"
  expected_version=$(jq -r --arg n "$name" '.artifacts[] | select(.name == $n) | .version' "$manifest")
  case "$expected_version" in ""|null|REPLACE_*) echo "missing reviewed version for $name" >&2; exit 1;; esac
  case "$name" in
    ffmpeg|ffprobe)
      if version_output=$(PATH=/usr/bin:/bin "$binary" -version 2>&1); then
        :
      else
        command_status=$?
        echo "version command failed for $name (exit $command_status)" >&2
        exit 1
      fi
      reported_version=$(printf '%s\n' "$version_output" | awk 'NR == 1 { sub(/^.* version /, ""); print $1; exit }')
      ;;
    yt-dlp)
      if version_output=$(PATH=/usr/bin:/bin "$binary" --version 2>&1); then
        :
      else
        command_status=$?
        echo "version command failed for $name (exit $command_status)" >&2
        exit 1
      fi
      reported_version=$(printf '%s\n' "$version_output" | awk 'NR == 1 { sub(/\r$/, ""); print; exit }')
      ;;
  esac
  [ "$reported_version" = "$expected_version" ] || {
    echo "version mismatch for $name: expected $expected_version, got ${reported_version:-unavailable}" >&2
    exit 1
  }
done

# Persistent yt-dlp worker (optional at runtime, but when the manifest pins one
# the bundle must carry a working entry; a missing entry silently degrades all
# video staging to the slow one-file path).
worker_entry_rel=$(jq -r '.artifacts[] | select(.name == "luno-ytdlp-worker") | .entry' "$manifest")
if [ "$worker_entry_rel" != "" ] && [ "$worker_entry_rel" != "null" ]; then
  entry="$root/bin/$worker_entry_rel"
  [ -x "$entry" ] || { echo "bundled yt-dlp worker missing or not executable: $entry" >&2; exit 1; }
  expected_version=$(jq -r '.artifacts[] | select(.name == "luno-ytdlp-worker") | .version' "$manifest")
  case "$expected_version" in ""|null|REPLACE_*) echo "unreviewed worker version" >&2; exit 1;; esac
  reported=$("$entry" --version 2>&1) || { echo "worker version command failed" >&2; exit 1; }
  [ "$reported" = "$expected_version" ] || { echo "worker version mismatch: expected $expected_version, got $reported" >&2; exit 1; }
  description=$(file -b "$entry") || { echo "worker architecture inspection failed" >&2; exit 1; }
  case "$description" in *arm64*) worker_arch=aarch64;; *x86_64*) worker_arch=x86_64;; *) worker_arch="";; esac
  [ -n "$worker_arch" ] || { echo "unable to determine worker architecture: $description" >&2; exit 1; }
  jq -e --arg arch "$worker_arch" '.artifacts[] | select(.name == "luno-ytdlp-worker") | any(.architectures[]; . == $arch)' "$manifest" >/dev/null || {
    echo "worker architecture $worker_arch is not in the reviewed artifact matrix" >&2
    exit 1
  }
fi

# A clean-machine smoke: PATH cannot provide a fallback. The managed directory
# is the only executable source used by the release process.
PATH=/usr/bin:/bin "$root/bin/ffmpeg" -version >/dev/null
PATH=/usr/bin:/bin "$root/bin/ffprobe" -version >/dev/null
PATH=/usr/bin:/bin "$root/bin/yt-dlp" --version >/dev/null
echo "bundle inspection and no-developer-PATH smoke passed"
