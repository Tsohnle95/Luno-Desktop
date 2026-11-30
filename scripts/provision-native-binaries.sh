#!/bin/bash
# Stage a platform's pinned managed binaries from release inputs.
#
#   scripts/provision-native-binaries.sh --platform macos|windows|linux \
#       [--input DIR] --out DIR
#
# macOS defaults to release-input/bin and src-tauri/resources/bin (the existing
# Tauri layout). Other platforms have no inputs yet; their manifests are
# explicitly "unprovisioned", and this script refuses them rather than shipping
# unverified binaries. Verification is by sha256 (or the documented onedir
# entry point), exactly like scripts/verify-native-binaries.sh.
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="macos"
INPUT=""
OUT=""
MANIFEST_OVERRIDE=""
while [ $# -gt 0 ]; do
  case "$1" in
    --platform) PLATFORM="$2"; shift 2 ;;
    --input) INPUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --manifest) MANIFEST_OVERRIDE="$2"; shift 2 ;;
    -h|--help) echo "usage: $0 [--platform macos|windows|linux] [--input DIR] --out DIR" >&2; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$PLATFORM" in
  macos|windows|linux) ;;
  *) echo "unsupported platform: $PLATFORM" >&2; exit 2 ;;
esac
[ -n "$OUT" ] || { echo "--out is required" >&2; exit 2; }
if [ -z "$INPUT" ]; then
  INPUT="$REPO/release-input/${PLATFORM}/bin"
  [ "$PLATFORM" = macos ] && INPUT="$REPO/release-input/bin"
fi
MANIFEST="$REPO/release/desktop-binaries.json"
[ "$PLATFORM" = macos ] || MANIFEST="$REPO/release/desktop-binaries.$PLATFORM.json"
[ -n "$MANIFEST_OVERRIDE" ] && MANIFEST="$MANIFEST_OVERRIDE"
[ -f "$MANIFEST" ] || { echo "missing manifest: $MANIFEST" >&2; exit 2; }
[ -d "$INPUT" ] || { echo "missing input directory: $INPUT" >&2; exit 2; }

python3 - "$MANIFEST" "$INPUT" "$OUT" "$PLATFORM" <<'PY'
import hashlib
import json
import os
import shutil
import sys

manifest_path, input_dir, out_dir, platform = sys.argv[1:5]
with open(manifest_path, encoding="utf-8") as handle:
    manifest = json.load(handle)
if manifest.get("platform") != platform:
    sys.exit(f"manifest platform is {manifest.get('platform')!r}, expected {platform!r}")
if manifest.get("status", "provisioned") != "provisioned":
    sys.exit(f"{platform} managed binaries are {manifest.get('status')}: {manifest.get('notes', '')}")

os.makedirs(out_dir, exist_ok=True)

def digest(path):
    with open(path, "rb") as handle:
        return hashlib.sha256(handle.read()).hexdigest()

for artifact in manifest.get("artifacts", []):
    name = artifact["name"]
    source = os.path.join(input_dir, name)
    if artifact.get("kind") == "onedir-zip":
        source = os.path.join(input_dir, name)
        if not os.path.isdir(source):
            sys.exit(f"missing onedir input: {source}")
        entry = artifact.get("entry") or f"{name}/{name}"
        if not os.path.isfile(os.path.join(source, entry)):
            sys.exit(f"{name}: missing onedir entry point {entry}")
        target = os.path.join(out_dir, name)
        if os.path.isdir(target):
            shutil.rmtree(target)
        shutil.copytree(source, target, symlinks=True)
        print(f"staged {name}/ (onedir bundle; zip pin not re-checkable)")
        continue
    if not os.path.isfile(source):
        sys.exit(f"missing input binary: {source}")
    expected = artifact.get("sha256")
    if not expected:
        sys.exit(f"{name}: manifest has no sha256; refusing an unpinned binary")
    actual = digest(source)
    if actual != expected:
        sys.exit(f"sha256 mismatch for {name}: {actual}")
    target = os.path.join(out_dir, name)
    shutil.copy2(source, target)
    if platform != "windows":
        os.chmod(target, 0o755)
    print(f"staged {name} (sha256 verified)")
print(f"provisioned {platform} managed binaries into {out_dir}")
PY
