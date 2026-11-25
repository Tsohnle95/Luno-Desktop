#!/bin/sh
# Verify a managed-binary directory against a pinned, reviewed manifest.
#
#   scripts/verify-native-binaries.sh [--platform macos|windows|linux] --bin-dir DIR
#
# Fails closed: an "unprovisioned" manifest (Windows/Linux today) is an error,
# not a warning, so an unverified binary can never reach a package. Artifacts
# without a sha256 are treated the same way.
set -eu
REPO="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$PLATFORM" in
  darwin) PLATFORM=macos ;;
  linux) PLATFORM=linux ;;
  mingw*|msys*|cygwin*) PLATFORM=windows ;;
esac
MANIFEST=""
BIN_DIR=""
while [ $# -gt 0 ]; do
  case "$1" in
    --platform) PLATFORM="$2"; shift 2 ;;
    --bin-dir) BIN_DIR="$2"; shift 2 ;;
    --manifest) MANIFEST="$2"; shift 2 ;;
    -h|--help) echo "usage: $0 [--platform OS] --bin-dir DIR [--manifest JSON]" >&2; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$BIN_DIR" ] || { echo "--bin-dir is required" >&2; exit 2; }
if [ -z "$MANIFEST" ]; then
  if [ "$PLATFORM" = macos ]; then
    MANIFEST="$REPO/release/desktop-binaries.json"
  else
    MANIFEST="$REPO/release/desktop-binaries.$PLATFORM.json"
  fi
fi
[ -f "$MANIFEST" ] || { echo "missing manifest: $MANIFEST" >&2; exit 2; }

python3 - "$MANIFEST" "$BIN_DIR" "$PLATFORM" <<'PY'
import hashlib, json, os, sys
manifest_path, bin_dir, platform = sys.argv[1:4]
with open(manifest_path, encoding="utf-8") as handle:
    manifest = json.load(handle)
if manifest.get("platform") != platform:
    sys.exit(f"manifest platform is {manifest.get('platform')!r}, expected {platform!r}")
status = manifest.get("status", "provisioned")
if status != "provisioned":
    print(f"{platform} managed binaries are {status}: {manifest.get('notes', '')}", file=sys.stderr)
    print("refusing to verify an unprovisioned platform", file=sys.stderr)
    sys.exit(2)
missing = []
for artifact in manifest.get("artifacts", []):
    name = artifact["name"]
    path = os.path.join(bin_dir, name)
    if artifact.get("kind") == "onedir-zip":
        # The pin is the source ZIP; the provisioned form is a directory, so the
        # archive hash cannot be re-checked here. Verify the documented entry
        # point instead and say so rather than implying a full hash check.
        entry = artifact.get("entry") or f"{name}/{name}"
        if not os.path.isfile(os.path.join(bin_dir, entry)):
            sys.exit(f"{name}: missing onedir entry point {entry}")
        print(f"ok {name} (onedir bundle; zip pin not re-checkable)")
        continue
    if not os.path.isfile(path):
        missing.append(name)
        continue
    expected = artifact.get("sha256")
    if not expected:
        sys.exit(f"{name}: manifest has no sha256; refusing to accept an unpinned binary")
    digest = hashlib.sha256(open(path, "rb").read()).hexdigest()
    if digest != expected:
        sys.exit(f"{name}: sha256 mismatch ({digest})")
    if platform != "windows" and not os.access(path, os.X_OK):
        sys.exit(f"{name}: not executable")
    print(f"ok {name}")
if missing:
    sys.exit(f"missing binaries: {', '.join(missing)}")
print(f"{platform}: all managed binaries verified")
PY
