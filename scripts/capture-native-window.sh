#!/bin/bash
# Capture the running native shell's window (macOS) for visual review.
#
#   scripts/capture-native-window.sh [output.png]
#
# Finds the luno-native window by owner name and size, then captures only that
# window (screencapture -l) so no other application content is included.
set -euo pipefail
OUT="${1:-/tmp/luno-native-window.png}"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
SWIFT="$(mktemp /tmp/luno-window-id.XXXXXX.swift)"
trap 'rm -f "$SWIFT"' EXIT

cat > "$SWIFT" <<'SWIFT_EOF'
import CoreGraphics
import Foundation

let options = CGWindowListOption(arrayLiteral: .optionAll)
guard let windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
    exit(1)
}
for window in windows {
    let owner = window[kCGWindowOwnerName as String] as? String ?? ""
    guard owner.lowercased() == "luno-native" else { continue }
    let bounds = window[kCGWindowBounds as String] as? [String: Any] ?? [:]
    let width = bounds["Width"] as? Double ?? 0
    let height = bounds["Height"] as? Double ?? 0
    if width > 900, height > 400, let number = window[kCGWindowNumber as String] as? Int {
        print(number)
        break
    }
}
SWIFT_EOF

WINDOW_ID="$(swift "$SWIFT" | head -1)"
if [ -z "$WINDOW_ID" ]; then
  echo "luno-native window not found; is the app running and on this Space?" >&2
  exit 1
fi
screencapture -x -l "$WINDOW_ID" "$OUT"
echo "captured $OUT (window $WINDOW_ID)"
