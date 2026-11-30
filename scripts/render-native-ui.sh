#!/bin/bash
# Render the native shell's UI headlessly to a PNG (software renderer).
#
#   scripts/render-native-ui.sh [output.png]
#
# Works without a window server: useful for visual review in CI, over SSH, or
# while another app owns the Space. Uses synthetic track data.
set -euo pipefail
# With --all <dir>, every route and dialog state is written as ui-<route>.png.
if [ "$#" -eq 0 ]; then
  set -- /tmp/luno-native-ui.png
fi
REPO="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="${HOME}/.cargo/bin:${PATH}"
cargo run --quiet --manifest-path "$REPO/apps/luno-native/Cargo.toml" --bin render_ui -- "$@"
