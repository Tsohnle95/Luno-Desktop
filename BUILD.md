# Building Luno

Luno has two shells over the same Rust engine in `crates/luno-core`:

- **Native Rust app** — `apps/luno-native`, the Slint shell. This is the app
  under active development and the default target for this guide.
- **Legacy React/Tauri app** — `src/` + `src-tauri/`. Still shipped while the
  native shell finishes cutover; commands are at the bottom.

Run all commands from the repository root.

## Requirements

- macOS 13 or newer.
- Rust stable (`rust-toolchain.toml`).
- Xcode Command Line Tools (`xcode-select --install`).
- Node 26 or newer (`.node-version`) only for the legacy Tauri shell and its
  frontend gates.
- `jq` and `file` only for managed-binary provisioning and bundle verification.
- `cargo` on `PATH`. If a double-clicked terminal cannot find it, run
  `export PATH="$HOME/.cargo/bin:$PATH"` or use the `.command` launcher.

## Native Rust app — see your changes

Double-click `dev-native.command`, or run:

```bash
cargo run --manifest-path apps/luno-native/Cargo.toml
```

This compiles a debug build of `luno-native` and launches the native Slint
window. It reads the same `com.ty.luno` settings and library as the app, so your
normal library and playlists appear. Close the window and rerun the command
after Rust or `.slint` edits; Cargo rebuilds incrementally.

If the app launches but media features stall, the managed media binaries are
missing from `src-tauri/resources/bin/`; see
[Managed media binaries](#managed-media-binaries). The UI itself does not need
them.

### Build a launchable native app bundle

```bash
./scripts/package-native-app.sh
open "dist-native/Luno Native.app"
```

This builds the native shell and download helper in release mode, assembles an
ad-hoc-signed development `.app` with the distinct identifier
`com.ty.luno.native`, and runs its headless self-check. Use
`--allow-missing-binaries` for a UI-only bundle:

```bash
./scripts/package-native-app.sh --allow-missing-binaries
```

This is a development bundle, not the final `com.ty.luno` release. The native
release handover (signing, notarization, updater, identifier) is still the
Phase 6 cutover described in
[`docs/decisions/native-shell-cutover.md`](docs/decisions/native-shell-cutover.md).

### Native release binary only

```bash
cargo build --release --manifest-path apps/luno-native/Cargo.toml
```

The binary lands at `apps/luno-native/target/release/luno-native`. Run it
directly for a quick release-profile check, or package it with the script above
to get a Finder-launchable `.app`.

### Headless native checks

```bash
# Engine + shell tests
cargo test --manifest-path crates/luno-core/Cargo.toml
cargo test --manifest-path apps/luno-native/Cargo.toml

# Engine link, scan, artwork, no window
cargo run --manifest-path apps/luno-native/Cargo.toml -- --self-check

# Render the native UI to a PNG with synthetic data
./scripts/render-native-ui.sh /tmp/luno-native-ui.png

# Capture the running native window (macOS)
./scripts/capture-native-window.sh /tmp/luno-native-window.png
```

## Managed media binaries

Downloads, previews, and video need the reviewed binaries in
`src-tauri/resources/bin/`. Native development reads that directory directly;
packaged native and Tauri apps bundle it.

```bash
LUNO_BINARY_SOURCE_DIR=release-input/bin \
  ./scripts/provision-desktop-binaries.sh
```

The reviewed `ffmpeg`, `ffprobe`, `yt-dlp`, and `luno-ytdlp-worker.zip` inputs
come from `release-input/bin/`; they are release inputs, not committed
downloads. Obtain them from the release owner and never download unreviewed
media binaries during a build. Provisioning verifies checksum, version, and
architecture against `release/desktop-binaries.json`.

## Legacy React/Tauri app

Only needed when working on the old shell or producing the current published
release. The native app does not use these commands.

### Test build

```bash
npm ci
npm run tauri -- dev
```

This starts Vite and launches the React/Tauri app with frontend hot-reload.

### Current release build (Tauri)

```bash
npm ci
LUNO_BINARY_SOURCE_DIR=release-input/bin ./scripts/provision-desktop-binaries.sh
npx tauri build --bundles app,dmg
./scripts/verify-desktop-bundle.sh \
  "src-tauri/target/release/bundle/macos/Luno Desktop.app"
```

Outputs:

| Output | Path |
|---|---|
| Web assets | `dist/` |
| Tauri app binary | `src-tauri/target/release/luno-desktop` |
| Tauri app bundle | `src-tauri/target/release/bundle/macos/Luno Desktop.app` |
| DMG | `src-tauri/target/release/bundle/dmg/*.dmg` |

Signing and notarization require Apple credentials (`APPLE_SIGNING_IDENTITY`,
`APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID`) and are normally handled by CI.
A local build without them is unsigned.

### Legacy frontend/engine gates

```bash
npm run verify
cargo test --manifest-path crates/luno-download-helper/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
npm run build
```

Return to the native app for day-to-day UI and playback changes; the Tauri
shell is retained only until the cutover release.
