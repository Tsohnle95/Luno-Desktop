#!/bin/bash
# Luno — legacy Tauri development mode.
# Double-click to start Vite, compile a debug build, and launch the React/Tauri
# app. For the native Rust/Slint app, use dev-native.command instead.
set -euo pipefail

cd "$(dirname "$0")"

print_step() { printf '\n\033[1;36m=== %s ===\033[0m\n' "$1"; }
print_ok() { printf '\n\033[1;32m=== %s ===\033[0m\n' "$1"; }

# A double-clicked .command file gets a minimal PATH from Terminal. Resolve
# the repository-pinned Node runtime as well as the Rust and local CLI tools.
source "$PWD/scripts/dev-env.sh"
luno_configure_dev_path "$PWD"
luno_require_node "$PWD"

if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust stable is required. Install rustup and ensure ~/.cargo/bin is available." >&2
  exit 1
fi
if [ ! -x "$PWD/node_modules/.bin/tauri" ]; then
  echo "Dependencies are not installed. Run npm ci in $PWD first." >&2
  exit 1
fi

print_step "Legacy Tauri development mode (frontend hot-reload + debug app)"
echo "For the native Rust/Slint app, use ./dev-native.command instead."
print_ok "Close this terminal (or press Ctrl+C) to stop the dev server and app."
exec npm run tauri dev
