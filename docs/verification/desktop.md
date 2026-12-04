# Luno Desktop Verification

Document role: canonical owner for operational procedures — setup, build,
verification, smoke testing, CI, supported platforms, and operational
debugging. Release packaging truth lives in `docs/release/desktop.md`.

This guide covers the active React/TypeScript/Tauri/Rust application. Historical
Python differential receipts remain in `docs/archive/python-to-tauri/` and on
the `legacy-python-desktop-final` archive tag.

## Toolchain

- Node 26 or newer: `.node-version` pins the minimum major and CI derives
  its runtime from that file, so release receipts are produced on Node 26.
  The launcher scripts (`scripts/dev-env.sh`) accept any newer major, so a
  current local Node builds without installing the pin; that build is
  exploratory relative to the CI receipt. Rust stable, pinned in
  `rust-toolchain.toml`.
- Dependencies resolve from lockfiles: `npm ci` (never plain `npm
  install` in CI or verification), `Cargo.lock` for Rust.
- Validation under any other toolchain is exploratory, not authoritative.
  If the active toolchain does not match the pins, re-run the final gate
  under the supported one before claiming a pass.

## Automated gates

Run from the repository root:

```bash
npm ci
npm run verify      # typecheck + vitest + docs check
cargo test --manifest-path crates/luno-core/Cargo.toml
npm run build
```

`vitest.config.ts` is the authority on which frontend tests execute
(`src/test/**` only).

The native migration adds a cross-platform gate
(`.github/workflows/native-desktop.yml`): the engine
(`cargo test --manifest-path crates/luno-core/Cargo.toml`) and the headless
Slint shell (`cargo test --manifest-path apps/luno-native/Cargo.toml`) run on
macOS, Ubuntu and Windows. Linux needs the ALSA development headers
(`libasound2-dev`) for cpal's host plus the winit/Slint windowing packages;
the workflow installs them. The native shell has no Node/WebView dependency, so
those runners are the authority for the Windows/Linux acceptance criterion;
local cross-checks on macOS are limited to the host target.

Visual review of the native shell does not need a window server:
`scripts/render-native-ui.sh` renders the real Slint component with the
software renderer to a PNG (`apps/luno-native/src/bin/render_ui.rs`), which is
also how layout regressions can be inspected over SSH or from CI. `--check`
renders all 18 states and fails if any frame is blank or nearly monochrome, and
the native CI job runs it on every platform. A macOS-only bundle job runs
`scripts/package-native-app.sh`, verifies the signature and bundled binaries,
and uploads `Luno Native.app` as `luno-native-macos-app`. For a live
window, `scripts/capture-native-window.sh` captures only the app's window.

For a production package:

```bash
npx tauri build
./scripts/verify-desktop-bundle.sh \
  "src-tauri/target/release/bundle/macos/Luno Desktop.app"
```

Live YouTube checks are opt-in and are reported as ignored by the default Rust
gate. The real download journey requires the reviewed media binaries from the
[release guide](../release/desktop.md) to be provisioned first, plus network
access. Run it explicitly with:

```bash
cargo test --manifest-path crates/luno-core/Cargo.toml \
  gate4_real_dl_test::real_helper_download_lands_in_unsorted_and_publishes_job_events \
  -- --ignored --exact
```

An ignored test is not evidence that the live download journey passed.

The DMG bundler deletes the intermediate `.app` after packaging, so to install
the release app into `/Applications` use `npx tauri build --bundles app` (or
`scripts/install-release-app.sh`). The installer resolves Node from
`.node-version`, stages and verifies the new bundle before closing the current
app, then replaces and verifies the installed copy. If replacing the app needs
administrator access, it prompts through `sudo`; a failed copy or verification
restores the previous bundle. The bundle verifier checks the managed binary
manifest, third-party notices, executable bits, checksums, architectures,
versions, and behavior with the developer PATH unavailable.

`./build-test.command` is the legacy Tauri end-to-end harness (Rust tests,
typecheck, frontend tests, production build, app launch, best-effort DMG)
for a macOS GUI session. `./dev.command` launches the legacy Tauri
development app. For the native Rust/Slint shell, use
`./dev-native.command` for a debug launch or `scripts/package-native-app.sh`
for a release-mode development bundle.

For daily use without a terminal window, `npm run launch` starts the same
development server detached (PID and logs live under the system temp
directory; `scripts/luno-tray.sh status|logs|stop` manages it).
`scripts/install-dock-icon.sh` builds a double-clickable `Luno Dev` app in
`~/Applications` from `scripts/Luno-Dev.applescript` that fires the launcher
in the background. The installer reveals it in Finder for manual docking; it
never modifies the user's Dock. Each click runs `luno-tray.sh restart`, so it
stops any running dev server and starts a fresh debug build; while it runs,
frontend edits hot-reload and Rust edits rebuild incrementally. Starting dev
quits the installed release app first: both share the single-instance port
(48713) and config, so they cannot run concurrently.
The installed `.app` is a generated local artifact holding this machine's
repository path — never commit it, and re-run the installer after moving the
repository.

The dev launcher runs the debug binary `src-tauri/target/debug/luno-desktop`;
the Dock-pinned `/Applications/Luno Desktop.app` is a RELEASE bundle and never
rebuilds — refresh it with `scripts/install-release-app.sh`.
The `.command` and Dock launchers resolve the Node major from `.node-version`
before starting Tauri, including the local `~/.local/share/orbit-toolchains`
install layout, so a GUI's reduced `PATH` does not silently skip the dev build.

## Known verification gaps (do not treat as passes)

- Root `tests/**/*.rs` are not wired into Cargo (no `[[test]]` targets;
  integration tests would live under `src-tauri/tests/`, which is empty).
  Executable Rust proof is the in-tree unit suites
  (`crates/luno-core/src/gate*_tests.rs`, `state.rs` tests) run by `cargo test`.
- Root `tests/contracts/contracts.test.ts` and
  `tests/logging/logs.test.ts` are assert-scripts outside the vitest
  `include` list; they do not run in `npm test`.
- Missing runtime, visual, accessibility, signing, notarization, device, or
  manual-journey evidence is inconclusive; it must not be reported as a pass.

## Compatibility gates

- Keep `com.ty.luno` unchanged.
- Exercise first-run migration against existing user-data fixtures.
- Run Desktop transfer export/import tests against
  `contracts/library-export/v1/`.
- Run the cross-repository Desktop → Mobile → Desktop transfer round trip using
  the equivalent Mobile codec and real v1 fixtures.
- Review every release path for `Luno Desktop.app` and the generated DMG.

## CI

- `desktop-tauri-foundation.yml` (push/PR touching `src/**`,
  `src-tauri/**`, configs): clean checkout, Node from `.node-version`,
  `npm ci`, docs check, typecheck, frontend build, `cargo test`.
- `desktop-tauri-release.yml` (manual dispatch): reviewed binaries,
  provisioning, typecheck, build, Rust tests, signed DMG, bundle verify,
  publish. Requires Apple signing secrets from the release owner.
- macOS 13+ is the only supported release target. Platform claims without
  a CI or smoke path exercising them must not be documented as supported.

## Slow-path diagnostics

The app writes only anomalies to `~/Library/Logs/com.ty.luno/diagnostics.log`
(rotated at 1 MB): transport commands slower than 150 ms, playback starts
slower than 100 ms with their `since_selection`/load/play/publish phases, audio
opens over 100 ms, first samples over 250 ms, event emissions over 50 ms, and
stats persistence over 250 ms. Ask for this file when a lag report cannot be
reproduced locally; it distinguishes webview/event delivery from audio device
or storage latency without a debugger.

## End-to-end transport harness

Run `LUNO_TRANSPORT_PROBE=1 VITE_LUNO_TRANSPORT_PROBE=1 LUNO_INSTANCE_PORT=48714 npm run tauri dev`.
The harness waits for the startup scan to settle, opens **All Music**, enables
shuffle, then clicks 15 random track rows and the real **Next** button,
reporting per-round invoke response, track-start, player-title and position
timings to
`$TMPDIR/luno_transport_probe.json` and on screen. It is compiled only when
`VITE_LUNO_TRANSPORT_PROBE=1`; the report command is inert without
`LUNO_TRANSPORT_PROBE=1`. Use it before release when touching transport, queue
snapshots, event delivery, or preview/video scheduling: the acceptance bar is
all 15 random rows under 150 ms invoke / 180 ms to start and Next under 100 ms
invoke / 100 ms to the player-title update. The harness deliberately waits six
seconds before measuring so speculative preview work would be running if it
were not correctly scoped. A release-build run after the admission fix measured
Next at 2 ms median / 5 ms max invoke and 8 ms median start.
