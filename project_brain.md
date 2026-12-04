# Luno Desktop Project Brain

Document role: canonical owner for cross-system architecture and durable
architectural invariants — subsystem/process boundaries, dependency
direction, ownership boundaries, major cross-system flows, cross-domain
invariants, and trust boundaries. Detailed module truth lives in
`docs/modules/`; operational procedures live in
`docs/verification/desktop.md` and `docs/release/desktop.md`. This
document never overrides those owners; routing pointers there stay short.

This is the architectural map for the active Luno Desktop repository. Source
and tests are authoritative when this document is stale. The former mixed
Python/Android brain is preserved at
`docs/archive/python-to-tauri/project_brain-monorepo.md` for historical detail.

## Product and technical invariants

- Human-facing product name: `Luno Desktop`.
- Tauri identifier: `com.ty.luno`; do not change it during ordinary work.
- Stack: React, TypeScript, Vite, Tauri 2, and Rust.
- Audio output is normalized to 44.1 kHz through the reviewed FFmpeg path.
- Heavy filesystem scanning, yt-dlp/process work, discovery, downloads, and
  artwork extraction stay off the UI thread. UI mutations are scheduled via
  the established callback/event boundary.
- Preserve the documented 56 px virtual-list row height and scroll-region
  clamping behavior where the legacy-compatible library UI still applies.
- Preserve existing user data, first-run migration, keychain/file migration,
  Room-independent transfer behavior, and all Tauri compatibility readers.

## Repository map

```text
├── src/                         # React shell (legacy; parity reference) + typed bridge
│   ├── app/                     # shell, bridge, and smoke probes
│   ├── components/              # reusable player/library/download UI
│   ├── state/                   # frontend projections and bounded caches
│   ├── views/                   # route-level desktop views
│   ├── shared/                  # shared TypeScript contracts
│   └── test/                    # Vitest component, bridge, and smoke tests
├── crates/luno-core/            # Rust engine: library, playback, downloads,
│   └── src/                     # discovery, video, transfer (Tauri-free)
├── src-tauri/                   # Tauri 2 shell for the React frontend (retired at cutover)
│   ├── src/main.rs              # command/event bridge and webview protocol
│   ├── resources/bin/           # managed helper and provisioned binaries
│   └── tauri.conf.json          # product, identifier, bundle resources
├── apps/luno-native/            # native Slint shell (migration target)
├── crates/luno-download-helper/ # native download helper (same contract as the script)
├── contracts/library-export/v1/ # language-neutral transfer schema and fixtures
├── release/                     # pinned binary manifest and notices
├── release-input/               # reviewed local binary input for provisioning
├── scripts/                     # provisioning and bundle verification
├── docs/                        # active architecture, decisions, product, release, verification
├── BUILD.md                     # native-first build and run guide
├── build-test.command           # legacy Tauri Rust/frontend/bundle harness
├── dev-native.command           # native Rust/Slint development launcher
├── dev.command                  # legacy Tauri development launcher
├── package.json                 # Node scripts and desktop package metadata
├── AGENTS.md                    # Desktop-specific agent constraints
└── project_brain.md             # this document
```

## Runtime boundaries and data flow

`crates/luno-core/src/state.rs` owns `AppState` (session state, library roots,
event publication, playback queue, task registry, settings, migration,
download jobs, discovery, preview, artwork, video). It is the single engine and
is Tauri-free: `crates/luno-core` carries no `tauri` dependency.

Two shells dispatch the same typed `Command`/`Event` boundary over it:

- `src-tauri/src/main.rs` — the Tauri 2 + React shell. It is the shipped app
  today and the parity reference; it is retired in the cutover release
  (`docs/decisions/native-shell-cutover.md`). JSON appears only at this
  boundary/mobile contract edge, never inside the engine.
- `apps/luno-native/` — the native Slint shell and migration target. It
  dispatches typed commands directly (no JSON), renders from `Event` payloads,
  keeps heavy work off the UI thread, and uses the same `com.ty.luno` data
  directory (settings, key, caches) as the Tauri app.
the session state, configured library roots, event publication, playback queue,
task registry, settings, migration status, download jobs, discovery, preview,
artwork, and video state. Synchronous work is dispatched through the existing
blocking-worker boundary so the Tauri/UI thread remains responsive. Ordinary
commands retain serial admission; Pause, Resume, volume, and job cancellation
use an independent shared lifecycle barrier so slow provider lookups cannot
block those controls. Shutdown takes the exclusive barrier before teardown.

Library scans validate and canonicalize configured roots, scan audio files off
the UI thread, derive stable media keys from filename metadata, and publish a
generation-guarded library snapshot. Mutations use safe-root containment and
atomic writes. A failed or incomplete root scan must not replace a previously
usable non-empty library with an empty snapshot.

Playback owns an authoritative queue and playback clock. Shuffle, repeat,
next/previous, queue mutations, media keys, recent-track state, and failure
recovery operate through the Rust state boundary. The frontend renders
snapshots and sends typed commands; it must not recreate backend queue policy.

Downloads use the bundled `luno-download-helper` and reviewed FFmpeg. Jobs
publish truthful progress, validate staged media, promote atomically inside the
configured library root, and trigger a coalesced rescan after success.

Artwork is lazy: scans do not load every embedded image. Visible frontend rows
request artwork through the Rust command boundary, which extracts bounded
embedded artwork and serves data URLs through a bounded cache. The frontend
cache is bounded and must retry entries evicted from its LRU.

Discovery and previews are visibility-scoped. Recommendation metadata is
validated before preview/download work; preview assets are temporary and
isolated from the persistent library until an explicit save operation.

The transfer codec implements `luno.library.export` v1. Manifests are
versioned, path-free, strictly validated, and merged additively. Fixtures in
`contracts/library-export/v1/` are part of the compatibility contract with
Luno Mobile and must remain identical in both repositories.

## Native shell (migration target)

`apps/luno-native` is a single binary over `luno-core` with a declarative Slint
UI (`ui/main.slint`, compiled by `slint-build`). It owns no library, queue or
download policy: it renders snapshots and dispatches commands. Heavy work
(scan, search, downloads, provider lookups, artwork search, transfers) runs on
worker threads and publishes back with `slint::invoke_from_event_loop`; models
are swapped whole rather than mutated per row.

On macOS, the native renderer takes the view's point bounds and the window's
backing scale together before drawing. A backing change wakes the display link
during window tracking. The Metal layer fits the last presented frame to the
view until a drawable at the new density is ready.

Memory is bounded by construction: raw artwork bytes are decoded into a byte
budget (`ArtworkTextures`, 32 MiB) instead of base64/data URLs, the artwork
cache in the engine is a 24 MiB LRU, and video is decoded by the bundled FFmpeg
into a single 480x270 RGBA frame at 12 fps rather than decoded in-process.

Headless probes (`--self-check` plus opt-in `--discover`, `--preview-prepare`,
`--video-check`, `--download-check`, `--artwork-check`, `--transfer-export`,
`--collection`, `--search`) exercise the engine wiring without a window; live
GUI appearance, device playback and the memory budgets remain owner-run
(`scripts/bench-memory.sh`, P0.4/P0.7).

`scripts/package-native-app.sh` builds the macOS development bundle
(`com.ty.luno.native`, ad-hoc signed, pinned managed binaries, bundled-first
resource discovery); `scripts/package-native-portable.sh` assembles
Windows/Linux layouts, and `scripts/verify-native-binaries.sh` fails closed on
unprovisioned or unpinned binaries.

## Persistence and migration

Keep `crates/luno-core/src/migration/first_run.rs`, `keychain.rs`,
`legacy_readers.rs`, and `crates/luno-core/src/persistence/legacy.rs` active. Their
legacy naming describes compatibility with existing Luno user data, not the
archived Python runtime. Do not remove or rename them as part of cleanup.

Stable identity and data locations include `com.ty.luno`, existing application
support/configuration paths, migration markers, favorites, settings, queue
semantics, and transfer manifests. Any deliberate compatibility change needs
its own migration design and tests.

## Verification

```bash
npm ci
npm run typecheck
npm test
npm run build
cargo test --manifest-path crates/luno-core/Cargo.toml
npx tauri build
```

Use `./build-test.command` for the local end-to-end harness when a macOS GUI
launch is appropriate. Use `scripts/verify-desktop-bundle.sh` against the
generated `Luno Desktop.app` to verify resources, checksums, architectures,
versions, and no-developer-PATH behavior.

## Ownership and change discipline

This repository is Desktop-only. Mobile development is at
https://github.com/Tsohnle95/Luno-Mobile. The final Python/Tkinter/Pygame
generation is frozen under the `legacy-python-desktop-final` tag/branch and is
not an active dependency. Do not bulk rename `Luno`, change identifiers, alter
the transfer format, modernize compatibility code, or refactor unrelated
modules as part of repository maintenance.

Update this file when the Desktop file registry, architecture, state/data flow,
technical constraints, release path, or compatibility boundary changes.
