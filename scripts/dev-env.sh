#!/bin/bash

# `.node-version` is the MINIMUM supported Node major, not an exact match:
# CI derives its runtime from that pin, so releases stay validated on that
# exact major, while a local machine may build with any newer major. The old
# exact-match check rejected a current Node (e.g. v26 against the v22 pin) and
# made the release installer unusable without installing the pinned version.

luno_node_major_from_file() {
  local repo="$1" version
  version="$(tr -d '[:space:]' < "$repo/.node-version")"
  printf '%s' "${version%%.*}"
}

luno_node_major_on_path() {
  command -v node >/dev/null 2>&1 || return 1
  node -p 'process.versions.node.split(".")[0]' 2>/dev/null
}

luno_configure_dev_path() {
  local repo="$1"
  local required_major current_major=""
  required_major="$(luno_node_major_from_file "$repo")"

  PATH="$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$repo/node_modules/.bin:$PATH"
  # Keep whatever Node PATH already resolves to when it satisfies the floor;
  # only fall back to a version-manager install of the pinned major when PATH
  # has nothing acceptable.
  current_major="$(luno_node_major_on_path)" || current_major=""
  if [[ "$current_major" =~ ^[0-9]+$ ]] && (( current_major >= required_major )); then
    export PATH
    return 0
  fi
  for candidate in \
    "$HOME"/.local/share/orbit-toolchains/node-v"$required_major".*/bin \
    "$HOME"/.nvm/versions/node/v"$required_major".*/bin; do
    if [[ -x "$candidate/node" && -x "$candidate/npm" ]]; then
      PATH="$candidate:$PATH"
      break
    fi
  done
  export PATH
}

luno_require_node() {
  local repo="$1"
  local required_major actual_major
  required_major="$(luno_node_major_from_file "$repo")"

  if ! command -v node >/dev/null 2>&1 || ! command -v npm >/dev/null 2>&1; then
    echo "Node.js $required_major or newer and npm are required. Install at least the version from $repo/.node-version." >&2
    return 1
  fi

  actual_major="$(luno_node_major_on_path)" || actual_major=""
  if [[ ! "$actual_major" =~ ^[0-9]+$ ]] || (( actual_major < required_major )); then
    echo "Node.js $required_major or newer is required by $repo/.node-version; found $(node --version 2>/dev/null || echo unavailable)." >&2
    return 1
  fi
}
