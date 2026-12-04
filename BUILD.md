# Building Luno Desktop

Practical commands for a test build and a production macOS bundle. Run every
command from the repository root. Canonical details live in
[`docs/verification/desktop.md`](docs/verification/desktop.md) and
[`docs/release/desktop.md`](docs/release/desktop.md).

## Requirements

- macOS 13 or newer.
- Node 26 or newer (the floor in `.node-version`); CI releases use that major.
- Rust stable (`rust-toolchain.toml`).
- Xcode Command Line Tools (`xcode-select --install`).
- `jq` and `file` for managed-binary provisioning and bundle verification.
- `cargo` on `PATH`. If a double-clicked terminal cannot find it, run
  `export PATH="$HOME/.cargo/bin:$PATH"` or use `dev.command`, which sets the
  repository's expected paths.
- Production only: the reviewed `ffmpeg`, `ffprobe`, `yt-dlp`, and
  `luno-ytdlp-worker.zip` inputs in `release-input/bin/`. These are release
  inputs, not committed downloads; obtain them from the release owner. Never
  download unreviewed media binaries during a build.

Install JavaScript dependencies once (and after `package-lock.json` changes):

```bash
npm ci
```

## Test build — fast iteration

Double-click `dev.command`, or run:

```bash
npm run tauri -- dev
```

This starts Vite, compiles a debug Rust build, and launches the React/Tauri
app. Frontend edits hot-reload. Close the terminal or press `Ctrl+C` to stop.

For the native Slint shell (migration target):

```bash
cargo run --manifest-path apps/luno-native/Cargo.toml
```

The native shell reads media binaries from `src-tauri/resources/bin/` when it
is not packaged. To exercise downloads, previews, or video from source, run the
production provisioning step below first.

### Test the packaged app without signing

```bash
npm run build
npx tauri build --bundles app
open "src-tauri/target/release/bundle/macos/Luno Desktop.app"
```

This uses the release profile but does not create a DMG. If the reviewed media
binaries are not provisioned, the app still starts but downloads, previews, and
video fail closed; bundle verification will also fail.

### Run the automated gates

```bash
npm run verify
cargo test --manifest-path crates/luno-core/Cargo.toml
cargo test --manifest-path apps/luno-native/Cargo.toml
cargo test --manifest-path crates/luno-download-helper/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml
```

`build-test.command` is the double-click version: it runs the Rust/frontend
tests, builds the app and DMG, and launches the packaged app.

## Production build — app + DMG

1. Provision the reviewed media binaries into the bundle resource layout.

   ```bash
   LUNO_BINARY_SOURCE_DIR=release-input/bin \
     ./scripts/provision-desktop-binaries.sh
   ```

   This verifies every checksum, version, and architecture against
   `release/desktop-binaries.json` before copying anything. Rerun it whenever a
   pinned binary changes (or after a clean checkout where
   `src-tauri/resources/bin/` is empty).

2. Build the frontend, app bundle, and DMG.

   ```bash
   npx tauri build --bundles app,dmg
   ```

   `npm run build` alone only produces the web assets in `dist/`; it does not
   produce a desktop app.

3. Verify the bundle.

   ```bash
   ./scripts/verify-desktop-bundle.sh \
     "src-tauri/target/release/bundle/macos/Luno Desktop.app"
   ```

   The verifier fails closed on missing/tampered binaries, wrong versions or
   architectures, missing notices, or a missing bundle icon.

4. Signing and notarization are separate from a local build. Without Apple
   credentials the bundle is unsigned. For a signed local/CI build:

   ```bash
   APPLE_SIGNING_IDENTITY="Developer ID Application: …" \
   APPLE_ID="…" APPLE_PASSWORD="…" APPLE_TEAM_ID="…" \
     npx tauri build --bundles app,dmg
   ```

   Official releases use the CI secrets owned by the release owner; signature
   and notarization acceptance can only be confirmed on macOS CI.

### Outputs

| Output | Path |
|---|---|
| Web assets | `dist/` |
| App binary | `src-tauri/target/release/luno-desktop` |
| App bundle | `src-tauri/target/release/bundle/macos/Luno Desktop.app` |
| DMG | `src-tauri/target/release/bundle/dmg/*.dmg` |

The current public preview is Apple Silicon (arm64) and macOS 13+. Build on the
architecture you intend to ship.

## Native development bundle

The Slint shell can be assembled into a separate development app:

```bash
./scripts/package-native-app.sh
```

This produces `dist-native/Luno Native.app` with the distinct identifier
`com.ty.luno.native`, ad-hoc signed. It is a development artifact, not a
release. Use `--allow-missing-binaries` for a UI-only build; media features then
degrade instead of failing the packaging step.
