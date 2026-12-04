#!/bin/bash
# Luno — native Rust/Slint development app.
#
# Double-click to compile and launch apps/luno-native with your current
# changes. This is the native shell, not the legacy React/Tauri app.
#
# Accepts the native shell's arguments, for example:
#   ./dev-native.command --self-check
#   ./dev-native.command --music-root "/Users/you/Music"
set -euo pipefail

cd "$(dirname "$0")"

export PATH="$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

print_step() { printf '\n\033[1;36m=== %s ===\033[0m\n' "$1"; }
print_err() { printf '\n\033[1;31m=== %s ===\033[0m\n' "$1"; }

print_step "Native Luno (Rust/Slint debug build)"

if ! command -v cargo >/dev/null 2>&1; then
  print_err "Rust stable is required. Install rustup and ensure ~/.cargo/bin is on PATH."
  exit 1
fi

if [ ! -f "src-tauri/resources/bin/luno-download-helper" ]; then
  echo "warning: managed media binaries are not provisioned." >&2
  echo "         Downloads, previews, and video will fail closed." >&2
  echo "         See BUILD.md → Managed media binaries." >&2
fi

exec cargo run --manifest-path apps/luno-native/Cargo.toml -- "$@"
