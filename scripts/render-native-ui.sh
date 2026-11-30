#!/bin/bash
# Render the native shell's UI headlessly to a PNG (software renderer).
#
#   scripts/render-native-ui.sh [output.png]
#
# Works without a window server: useful for visual review in CI, over SSH, or
# while another app owns the Space. Uses synthetic track data.
set -euo pipefail
OUT="${1:-/tmp/luno-native-ui.png}"
REPO="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="${HOME}/.cargo/bin:${PATH}"
cargo run --quiet --manifest-path "$REPO/apps/luno-native/Cargo.toml" --bin render_ui -- "$OUT"
