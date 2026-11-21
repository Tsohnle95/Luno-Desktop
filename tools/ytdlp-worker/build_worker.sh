#!/bin/sh
# Build the persistent yt-dlp worker (PyInstaller onedir) and package it for
# the release input directory. The release owner supplies the reviewed zip;
# this script documents and reproduces it.
#
# Usage: tools/ytdlp-worker/build_worker.sh [/path/to/python3.12]
# Output: release-input/bin/luno-ytdlp-worker.zip (+ sha256 on stdout)
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
python=${1:-${PYTHON:-python3}}
out_dir=${LUNO_WORKER_OUT:-$root/release-input/bin}
work=${LUNO_WORKER_BUILD:-$root/src-tauri/target/ytdlp-worker}
venv=$work/venv
dist=$work/dist
export PYINSTALLER_CONFIG_DIR="$work/pyinstaller-config"

rm -rf "$work"
mkdir -p "$work" "$out_dir" "$PYINSTALLER_CONFIG_DIR"
"$python" -m venv "$venv"
"$venv/bin/pip" install --quiet --upgrade pip
"$venv/bin/pip" install --quiet -r "$here/requirements.txt"

# Offline protocol tests first: they must not need the network.
"$venv/bin/python" -m pytest "$here/tests" -q 2>/dev/null || \
  "$venv/bin/python" -m unittest discover -s "$here/tests" -q

"$venv/bin/pyinstaller" \
  --noconfirm --clean --onedir \
  --name luno-ytdlp-worker \
  --distpath "$dist" --workpath "$work/build" --specpath "$work" \
  --collect-all yt_dlp \
  "$here/worker.py"

entry=$dist/luno-ytdlp-worker/luno-ytdlp-worker
version=$("$entry" --version)
echo "worker entry: $entry"
echo "embedded yt-dlp: $version"
expected=$(sed -n 's/^yt-dlp==//p' "$here/requirements.txt")
[ "$version" = "$expected" ] || { echo "version mismatch: expected $expected, got $version" >&2; exit 1; }

archive=$out_dir/luno-ytdlp-worker.zip
rm -f "$archive"
( cd "$dist" && ditto -c -k --sequesterRsrc --keepParent luno-ytdlp-worker "$archive" )
echo "archive: $archive"
echo "sha256: $(shasum -a 256 "$archive" | awk '{print $1}')"
echo "bytes: $(wc -c < "$archive" | tr -d ' ')"
