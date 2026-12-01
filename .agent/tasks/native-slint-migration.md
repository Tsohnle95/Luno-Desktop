# Task: Native cross-platform UI (Rust core + Slint), memory-first

Status: ACTIVE

## Goal

Replace the Tauri/React desktop shell with a single-process Slint UI over the
existing Rust engine, shipping macOS + Windows + Linux from one codebase with
the smallest *practical* memory footprint and full feature parity. Keep the
Tauri app buildable until the native app proves parity and budgets.


## Rounds 146-159 — measured parity loop

The owner rejected the earlier "matched" claims: icons were approximations and
verification was coarse. Current method: port exact CSS/SVG values, then measure
element boxes (1x crops, pixel text boxes) and report per-region diff deltas.

Done: exact web SVG icons (WebIcon), hero CSS overlay + glow removal (hero
samples now match within ~5/channel), search pill (chord 472..808 vs ref
471..809), sidebar header (title 23/92 exact, chips 136..144), queue tabs
(950..994 / 88..98 exact), footer elapsed (189..206 / 765..771), player meta
(703..730 vs 707..739), player inset (art 26 vs 24), table header glyphs
(277/359 vs 276/358).

Region diff now: topbar 6.2, sbhead 7.4, theader 4.9, qhead 9.5, heroact 17.7,
footer 9.6 (percent differing pixels; content regions are data-dominated).

Open: row date column (measurement ambiguous - need 1x row crop), hero action
buttons, font metrics (documented), reference-session data.

## Round 164 — sidebar cards measurement

1x crops of the first sidebar card: chip row matches (136..144), title x matches
(88), but the card block starts ~9 px lower than the reference (native card top
~190 vs reference ~181; title glyphs 202 vs 188). The list sits after a 4 px
spacer with 17 px gaps, so moving it up needs a layout restructure rather than a
guess. Left unchanged this round; recorded as open.

## Round 177 — post-UI-change receipt

After the measured-parity changes (icons, hero, cards, rows), the macOS app
rebuilt and its self-check passed: "self-check ok: 4343 tracks"; native 37 tests
green. CI for the latest push is still queued (account Actions limit).

## Round 176 — row-title measurement caveat

Splitting the row into title (white) and artist (grey) bands gave an
inconsistent reference box: threshold 200 in y 388..416 found only x 356..369
(13 px wide) for a title that visibly spans ~120 px, while the artist band reads
416..423 (native 420..429). The native title band (401..412) is self-consistent.
Conclusion: the reference row's title pixels are dimmer than the threshold at
that band (hover/selection shading or a different capture state), so the 8 px
vertical delta is not trustworthy and the row was not moved vertically.

Home section head "Made for you": reference 288..425/194..204, native
290..428/194..204 - matches within 2 px.

## Round 172 — measured parity table (reference capture vs live render)

Region diff (percent of pixels differing beyond 10% per channel):

| Region | Diff | Note |
|---|---|---|
| topbar | 6.2% | icons exact; font metrics |
| sidebar header | 5.4% | title/chips/art boxes match |
| table header | 4.9% | glyphs at 277/359 vs 276/358 |
| queue header | 7.6% | tabs exact (950..994, 1019..1119) |
| hero actions | 13.9% | play 64 px circle, pill/shuffle measured |
| footer | 9.6% | elapsed 189..206, meta 703..730, art 26 |

Measured element boxes that now match the capture: search pill 472..808
(ref 471..809); hero eyebrow/title/subtitle tops 169/205/248; hero art band
242 (ref 242); sidebar art 27..74/190..234 exact; sidebar title 23/92; queue tabs
exact; footer elapsed and art inset within 2 px; table star/duration columns.
Remaining residuals are content data (different artwork/queue items), font
rasterization (Slint vs WebView) and icon anti-aliasing.

## Round 145 — live capture still unavailable

Retried after waking the display: the app logs window shown/visible, but the
window server lists no main window (only menu-bar items), so screencapture
returns a 1920x30 menu-bar strip. The headless real-artwork pairs remain the
evidence. No code changes this round.

## Gate receipt — round 144

- Engine 320 tests: **5 consecutive full runs green** after the isolated-temp
  cancellation test was de-flaked (poll for cleanup instead of an immediate
  assert).
- Native 37, helper 6 contract tests, frontend 291 (24 files) + docs check.
- 20 snapshot states; paired real-artwork captures for All Music and Home in
  dist-native/ui-parity.
- CI: queued on the account's Actions limit (all recent pushes); local gates are
  the receipt.

## Native UI parity — round 140 (final pairs)

Both paired captures regenerated from the current build with real artwork
(render_ui --live): dist-native/ui-parity/side-by-side.png and
home-side-by-side.png. Panel bounds, hero, table columns, queue and player align;
remaining differences are data (recommendations/session history, sort order in
the fixture) and the documented bold-face width delta.

## Native UI parity — round 139 (font investigation)

Font families are honoured by Slint (a "Courier New" title measured 215 px vs
173 px for the default), but "Helvetica Neue" and "Helvetica" render the same
173 px width as the default face. So the remaining width delta against the
WebView is a bold-face/advance-width difference, not a missing family. The hero
title keeps the 3 px letter-spacing compensation (196 px vs the reference's
202 px); body text remains ~10-15% narrower at equal cap height and is left
uncompensated rather than tracked unevenly.

## Native UI parity — round 136 (sweep complete)

Dialog sweep at 1180x801 finished: reviewed-delete, edit-metadata, playlist-URL
and sync-candidate dialogs verified; primary actions sit on one row, the URL
save is accented, and duplicate Cancels are gone (sync-candidates relies on the
shared Cancel, sync-log keeps Close). Earlier in the sweep: accent checkboxes
and volume slider, Downloads placeholders, collection pages using the table
row, and the queue kept visible in staged snapshots.

All 19 states render consistently at the reference size; paired real-artwork
captures for All Music and Home live in dist-native/ui-parity. Known gaps stay:
font metrics, Home data differences, live-window verification (display/session),
and queued CI (account Actions limit).

## Native UI parity — round 130 (evidence path)

Paired captures with **real artwork and real library data** live in
`dist-native/ui-parity/` (`side-by-side.png`, `home-side-by-side.png`,
reference and native halves at 1180x801 / 1179x795). They are produced by
`render_ui --live`, which now uses the app's ArtworkTextures and normalized
recommendation lookups, so no WindowServer is involved.

Fixed in rounds 127-129: Home cards carry artwork through a HomeCard model
(no paint-time pure callback), fixtures no longer overwrite live cards, and
recommendation titles normalize (`22` matches `22 (feat. Delaney)`, with an
artist fallback). The live app builds the same models on every Home refresh.

Open: font-metric differences (Slint vs WKWebView; no font embedding),
reference data differences (recommendations/session history), and live-window
verification, which the machine's display/session state keeps blocking (windows
report 0x0/offscreen). CI has been queued for hours (account Actions limit).

## Native UI parity — round 116

Correct side-by-side capture (both 1180x801 content) in
dist-native/ui-parity/side-by-side.png. Typography measured: reference title
202 px wide at 30 px cap; native 173 px at the same cap, so 3 px letter-spacing
brings it to 196 px. Star/clock/date columns and the queue tab inset adjusted
from the composite. Remaining: row text still renders slightly wider than the
webview, and the native player's progress bar sits ~20 px right.

## Native UI parity — round 113

Added the "Recently downloaded" sidebar scope (the 50 newest tracks by added
timestamp, matching the web's pin) with rows and mosaic ids, and a soft radial
hero glow. Live autoplay capture at 1180x801 now shows: the reference queue
structure (now-playing row, "Next from: <source>" + count, upcoming rows), the
downloads scope in the sidebar, and the playing transport. Remaining: a final
sub-20-pixel pass on the table's star/clock columns and the queue's now-playing
``heartbeat``.

## Native UI parity — round 112 (hands-free captures)

`LUNO_AUTOPLAY=1` starts the first library track quietly at launch so live
captures need no owner interaction. The queue now renders the reference
structure: "Now playing" row, "Next from: <source>" with a song count, then the
upcoming rows (the current row is split from the list in the pump). Table
columns nudged to the reference star/duration insets. Remaining: the sidebar's
"Recently downloaded" virtual scope, the hero's radial glow, and a final
pixel pass on the queue/columns.

## Native UI parity — round 135 (live window)

Launched the packaged app at the reference content size (1180x801, via
LUNO_WINDOW_W/H) and captured its window directly. Measured: panels 8..248 /
256..924 / 932..1172 vs the reference 7..247 / 255..923 / 931..1171; hero
64..~350 vs 64..352; player 682..801 in both. Fixed the visible scrollbars
(macOS overlay scrollbars are hidden in the reference) and left-aligned the
sidebar cards (the ListView had centred the fixed-width card). Remaining
deltas: hero text block ~8 px, queue rhythm ~5 px, player left inset ~20 px,
sidebar card art 40 px vs 48 px.

## Native UI parity — round 134 (measured against captures)

Built a live comparison path: `render_ui --live` bootstraps the real engine
snapshot and `LUNO_RENDER_W/H` renders at the owner's window size. Measured the
reference (All Music, 1180x801) with pixel scans: panels at 7..247 / 255..923 /
931..1171, row top 64, hero 64..352, player 682..801. Native now measures
8..248 / 256..924 / 932..1172, hero 64..~350, player 682..801.

Fixed along the way: panels were invisible (same colour as the background, no
gaps or radius); the row was centred by the window instead of pinned (x=0);
the sidebar expanded to 373 px because the row's width ignored the queue; hero
copy and actions sat at the wrong offsets; the table had an extra Album column;
queue pills and arrows differed; the player progress inset and right-hand group
were off; Home lacked its greeting, subtitle and card layout.

Known deltas in the paired captures (dist-native/ui-parity): sidebar artwork is
swatches in the renderer, Home's Made-for-you row is empty without a playing
track, and player/progress insets are within ~20 px. Real-window captures with
the app playing are still the final arbiter.

## Native UI parity — round 132 (owner screenshot review)

Owner review against live captures found: sidebar cards did not navigate
(selecting a scope only swapped the model under the current route), the song
page was unreachable, Home was not the React dashboard, and the library table
had an extra Album column / wrong hero colour. Fixed: select-scope now opens the
library; double-click (and a context-menu "Open song page") opens the song view;
Home rebuilt with the local greeting, subtitle and artwork card sections;
library table is # / Title / Date added / star / clock with separators; hero
gradients are the web's name-hash (All Music -> purple); queue defaults open
with tabs; drawn speaker and avatar icons.

## Native UI parity — state at round 111

Additions since round 100: accessibility roles/labels on every control, queue
artwork thumbnails, responsive table columns when the queue opens, the video
pane explaining staging instead of a black rectangle, video-wait snapshot state
(19 total), tested duration/date formatters (native 36). CI has been queued for
seven consecutive pushes since 23:53Z — all jobs, no starts — which points at
the repository's Actions minutes/spending limit, not the code. Local gates:
engine 320, native 36, 19 snapshots, docs check. Awaiting the owner's live pass
(visual parity, scroll feel, video).

## Native UI parity — state at round 100

Done: top bar (history/home/search/avatar), Your Library sidebar with artwork
cards and chips, three-column grid (sidebar/main/queue), library hero + sortable
table, full-width player with drawn icons, Home/Discover/Downloads/Settings,
dark fields, pill actions everywhere (67 converted), dialogs, accent switch with
persistence (green/orange), drawn close icons. Snapshot coverage: 18 states,
full-frame blank guard.

Open: (1) live pass for video staging (ready-path fix + [luno-video] log in
place) and scroll feel (artwork prefetch in place); (2) CI confirmation — the
last three pushes are queued on GitHub's runners; (3) the external items
(Windows/Linux, pinned binaries, signing, cutover). Local gates green: engine
320, native 35, helper 6, 18 snapshots, docs check.

## Native UI parity (active, macOS)

Owner review (2026-11-30): the native chrome is not the shipped UI and must be
recreated to match the React shell before further live testing. Reference:
`docs/assets/reference-react-shell.png` (captured from the installed app) plus
`src/styles/tokens.css` / `layout.css` and `src/components/LibrarySidebar.tsx`.

Design inventory (the target):

- **Top bar** (56 px, black): back/forward chevrons, home button, centered
  search pill ("Search a song" with magnifier and clear), avatar (opens
  settings).
- **Sidebar** (#000–#121212, 240 px): "Your Library" + create button;
  Playlists/Albums chips + filter; playlist cards with 2×2 artwork mosaics,
  name and "N songs"; selected card uses the raised surface.
- **Main**: notices strip; hero block with the scope's gradient, mosaic,
  "Library" eyebrow, large scope title, "Luno · N songs · M match", round
  play, shuffle, Favorites pill; table header `# / Title / Date added /
  duration`; 56 px rows with 40 px art, title (+accent when playing), artist,
  date, favorite star, duration.
- **Queue** (right, 240–280 px): Queue / Recently played tabs, "Now playing",
  "Next from: <playlist>" with song count, 56 px rows.
- **Player bar** (118 px, black): 48 px art + title/artist; centered shuffle,
  previous, 46 px accent play/pause, next, repeat; favorite + volume on the
  right; full-width progress with elapsed/duration.
- Accent is a web-local preference (green default, orange optional); the
  native shell currently hardcodes green.

Phases: **U0** inventory + reference (done) · **U1** player bar + preview
display (done) · **U2** top bar + library sidebar cards/mosaics (done) ·
**U3** three-column grid, Home hero + table (done) · **U4** queue column
(done) · **U5** Discover, Downloads, Settings (accent switch + persistence),
Recent/Song button sweep (done) · **U6** dialogs: dark fields, pill actions,
picker rows (done) · **U7** remaining: scroll feel (artwork prefetch landed,
awaiting live confirmation) and video ready-path fix (landed, awaiting log).

Bundle re-verified after the rebuild: 4,342 tracks, 43.7 MB headless RSS.

Owner-reported issues (2026-11-30): scrolling is jumpy (suspect per-row artwork
decode on the UI thread); Discovery previews were audible but not shown as the
playing item (fixed in U1: preview title/artist now drive the player bar);
video showed "downloading video… 99%" over a black pane (the same build renders
frames once staged — needs a log from the failing run; U5 revisits the video
pane).

## Scope decision (2026-11-30, round 73)

Windows and Linux work is **paused by owner decision**; the migration continues
on macOS only. P5.2 (SMTC, taskbar, MSI) and P5.3 (MPRIS runtime validation,
portals, AppImage/deb) are deferred with their compile-level work intact. The
macOS finishing plan below replaces them for now; the Windows/Linux sections
stay in this file so nothing is lost.

### macOS finishing plan

| Phase | Work | Owner |
|---|---|---|
| M1 | Live pass with `docs/verification/live-pass.md` (audio, video, interaction, media keys) | owner + agent fixes |
| M2 | Record release-build budgets (idle/browse/playback/video/download) in the live-pass table | owner |
| M3 | Fix M1/M2 findings; keep snapshots and CI green | agent |
| M4 | Developer ID signing + notarization via the CI scaffold (`APPLE_*` secrets); notarized `.app` artifact | owner credentials, agent wiring |
| M5 | Auto-update decision (manual download vs Sparkle/updater) and implementation | product + agent |
| M6 | `com.ty.luno` cutover, Tauri shell retirement, release notes | owner sign-off |

## Status snapshot (2026-11-30, round 66)

- **Code**: engine `crates/luno-core` (**319 tests**), native Slint shell
  (**33**), native helper (**6** contract tests), `npm run verify` **291** +
  docs check, `npm run build`, Tauri shell check. The CI workflow
  `.github/workflows/native-desktop.yml` is **9/9 green** on macOS, Ubuntu and
  Windows (engine tests on macOS/Ubuntu, engine build on Windows, native tests
  on macOS/Ubuntu, native build on Windows, release artifacts on all three).
- **Parity**: A1–A7, A9 and the A10 audit are done. **A8 export is unblocked**:
  NFKC id folding + contract-safe ref canonicalisation, live
  `transfer export: 1321852 bytes` for 4,339 tracks; preview/apply are wired.
  The import round-trip against the mobile fixtures has not been exercised live.
- **Platform**: one cpal backend across CoreAudio/WASAPI/ALSA (last two
  compile-level only); transport policy is platform-neutral with a test matrix;
  macOS media keys active; **Linux MPRIS2 implemented** (manual `Server` route,
  compile-verified by CI, runtime needs a Linux desktop); Windows SMTC is
  specified in `docs/modules/playback.md` and reported as unavailable.
- **Packaging**: macOS dev bundle `com.ty.luno.native` (ad-hoc, bundle-first
  resources) re-verified — download 11,087,385 bytes, previews
  `prepared=2`, video staged + 518,400-byte frame, **43.9 MB** headless RSS.
  CI artifacts per OS carry the shell + native helper and **UI snapshots on all
  three platforms**. `provision-native-binaries.sh` / `verify-native-binaries.sh`
  fail closed on unprovisioned manifests.
- **Visual**: `apps/luno-native/src/bin/render_ui.rs` renders the real component
  headlessly — 18 states (routes, dialogs, video) with
  `scripts/render-native-ui.sh --all <dir>`.
- **Owner gates**: push **done** (CI green); transfer decision **taken**
  (option A, ids fold). Remaining: live audio/video/parity pass and the
  P0.4/P0.7 budgets on the release build; Windows/Linux pinned binaries;
  Developer ID signing/notarization + update decision; `com.ty.luno` cutover.

### Remaining work — owner and blocker

| Item | Owner | Blocker | Ready when |
|---|---|---|---|
| Windows SMTC | engineer with a Windows host | WinRT interop cannot be compiled/verified from macOS | implementation plan in `docs/modules/playback.md` |
| Windows/Linux pinned binaries | release owner | sourcing + licence review of ffmpeg/ffprobe/yt-dlp/worker | drop into `release-input/<os>/bin`, then provision + verify |
| Developer ID signing / notarization | release owner | Apple credentials | runbook in `docs/release/desktop.md` |
| Auto-update | product | decision (manual vs Sparkle/updater) | P6.3 |
| `com.ty.luno` cutover | release owner | parity + budget sign-off | `docs/decisions/native-shell-cutover.md` |
| Live pass + budgets | owner | GUI, audio device, GPU | commands under "Owner gates" |

## Acceptance criteria

- [x] One Rust UI process + transient tool processes (ffmpeg/ffprobe/yt-dlp);
      no webview, no GPU/network helper processes.
- [x] Release builds on macOS, Windows, Linux from the same source tree.
      CI matrix green on 2026-11-30: engine tests (macOS/Ubuntu), engine release
      build (Windows), native tests (macOS/Ubuntu), native release build
      (Windows), and release artifacts on all three.
- [~] Feature parity matrix (A1–A9 below) signed off item by item. A1–A7, A9
      are done; A8 is wired and tested but its live export is blocked on the
      track-id decision (owner). Sign-off requires the owner GUI pass.
- [~] Measured release-build budgets on the reference library (≈3.8k tracks).
      Headless floor on the real 4,317-track library: 44.6 MB release. The GUI
      numbers below still need the owner run:
      idle ≤ 80 MB RSS · browse/scroll ≤ 140 MB · playback ≤ 150 MB ·
      video open ≤ 200 MB · download peak ≤ 250 MB ·
      full-window scroll at 60 fps (≤16 ms frame, p95).
- [x] No base64 artwork on the UI path; artwork textures bounded by an explicit
      byte budget with LRU eviction (raw bytes, 32 MiB texture budget, 24 MiB
      engine byte cache).
- [x] Existing on-disk behavior preserved: library root layout, filename-derived
      track ids, `.luno_video_index.json`, `.downloaded_vids` markers,
      settings/migration readers, favorites, play stats. Ids changed once for
      tags with Unicode compatibility forms (NFKC fold, option A); play counts
      for those tracks reset, favorites/playlists are path-based.
- [~] Playback lifecycle preserved: queue ownership, clock, crossfade, media
      keys / Now Playing per OS. Same engine; macOS media keys active,
      Windows/Linux explicitly unavailable (seam), sleep timer implemented by
      neither shell.
- [~] Download promotion, validation, markers, and the transfer v1 contract
      round-trip unchanged (mobile compatibility). Promotion/validation are
      unchanged (engine tests + live `--download-check`); transfer live export
      is blocked (A8).
- [~] Accessibility: every interactive control now exposes a role and label
      (buttons, chips, playlist cards, queue rows, fields, transport); the
      VoiceOver / Narrator / Orca audit (focus order, activation, keyboard-only)
      still needs an owner run.
- [ ] Tauri shell removed only after parity + budgets are recorded and a
      rollback decision is made (kept buildable until then).

## Relevant context

- Routing/architecture: `AGENTS.md`, `project_brain.md`.
- Engine today: `src-tauri/src/lib.rs`, `src-tauri/src/state.rs` (`AppState`,
  command dispatch, event envelopes), `src-tauri/src/playback/`,
  `src-tauri/src/library/`, `src-tauri/src/download/`, `src-tauri/src/video/`,
  `src-tauri/src/preview/`, `src-tauri/src/transfer/`.
- Shell today: `src/app/Shell.tsx`, `src/views/`, `src/components/`,
  `src/state/`, `src/shared/contracts.ts`, `src/app/bridge.ts`.
- Docs: `docs/modules/frontend.md`, `docs/modules/library.md`,
  `docs/modules/playback.md`, `docs/modules/downloads-discovery.md`,
  `docs/modules/contracts.md`, `docs/release/desktop.md`,
  `docs/verification/desktop.md`.
- Tests: `cargo test --manifest-path src-tauri/Cargo.toml` (313 lib tests),
  `src/test/**` (291 vitest), gate suites `src-tauri/src/gate*_tests.rs`.

## Invariants / constraints

- Never change `com.ty.luno`, the transfer v1 shape, or pinned managed
  binaries without a reviewed release-grade change.
- Playback queue/clock ownership stays in the engine; the UI renders snapshots
  and sends commands, never reimplements policy.
- Library scans stay generation-guarded; identity keys stay filename-derived.
- Blocking work (scan, yt-dlp, ffmpeg, downloads) never runs on the UI thread.
- 56 px virtual-list row height and scroll clamping remain (UI contract).
- One shared UI codebase: no per-OS UI forks; OS differences live behind a
  `Platform` trait.

## Affected surfaces

- New crates: `crates/luno-core` (engine, Tauri-free), `crates/luno-ui-slint`
  (UI), `apps/luno-native` (binary + platform integration).
- Existing `src-tauri` becomes a thin Tauri adapter over `luno-core` until
  removal; `src/` (React) frozen for fixes only during migration.
- Packaging/CI: `.github/workflows/`, `scripts/`, `release/`.
- Docs: router + module docs above.

## Phases and work checklist

Status legend: [ ] pending · [~] in progress · [x] done · [!] blocked.

### Phase 0 — Decisions, spike, baseline (gate: recorded here)

- [x] P0.1 **License decision (release gate).** Slint is tri-licensed:
  GPL-3.0-only, Slint Royalty-free 2.0, or commercial. **Royalty-free 2.0**
  permits closed-source desktop apps provided the `AboutSlint` widget is
  reachable from an About screen (or the Made-with-Slint badge is shown on the
  download page). Release obligation recorded in P6 (add About screen/badge).
  Owner may still override to GPL/commercial; no development blocker.
- [x] P0.2 **Pin toolkit + renderers.** `slint = "1.19.1"` (verified on
  crates.io). Default feature set already bundles `renderer-femtovg` AND
  `renderer-software`; femtovg is the runtime default, software selectable via
  `SLINT_BACKEND=winit-software` for the benchmark. Alternative if Slint fails
  the gate: egui 0.37 (MIT/Apache, no license gate).
- [~] P0.3 **Accessibility spike.** Verify AccessKit coverage in Slint on
  macOS/Windows/Linux (focus, roles, screen-reader output) against the
  checklist in `docs/verification/desktop.md` (new native section).
  *Compile-level proven*: `slint/accessibility` pulls `accesskit` +
  `accesskit_winit` (`accesskit_unix` on Linux) into the native build.
  Screen-reader behaviour still needs manual runs (owner).
- [~] P0.4 **Baseline benchmark harness.** `scripts/bench-memory.sh` measuring
  RSS, peak RSS, CPU and frame time for: idle, library scroll, playback,
  video open, download. Record current Tauri numbers as the control
  (owner-provided: ~421 MB total across 5 processes).
- [x] P0.5 **Budgets + reference library** frozen in this file (see Acceptance).
- [~] P0.6 **Spike app** compiles and opens a window with `AppState` wired
  (library snapshot + play/pause) on macOS; renderer feature sets recorded.
  *Compile+link proven* (`apps/luno-native`, see progress log); the window has
  not been opened yet — launching a GUI from the agent shell is deferred to an
  owner run.
- [ ] P0.7 **Go/no-go review** against budgets with the spike measurements.

### Phase 1 — Core extraction (UI-independent)

- [x] P1.1 Workspace layout: `crates/luno-core` (engine), `apps/luno-native`
  (Slint shell), `src-tauri` (Tauri shell) depends on `luno-core`. Each crate
  keeps its own target dir; no root workspace yet (Tauri CLI expects
  `src-tauri/target`).
- [x] P1.2 Remove Tauri types from core. `video/stream.rs` now returns a
  neutral `StreamResponse` (status/headers/body); the shell maps it into
  `tauri::http::Response`. `Process`/paths/media-session already platform-
  guarded inside core. `luno-core` has **zero** Tauri dependencies
  (`cargo tree -p luno-native` contains no `tauri` crate).
- [x] P1.3 Typed in-process API. In-process consumers use the typed `Event`
  enum (`pending_events()`), typed snapshots (`library()`, `playback`) and
  typed `AppState` methods; no `serde_json::Value` crosses into the native UI.
  The JSON codec stays only at the Tauri/webview boundary and for the mobile
  transfer manifest (contracts v1).
- [x] P1.4 Event bus: generation-guarded publication, coalescing and bounded
  delivery already live in `AppState`; the native shell will pump typed
  events on a UI timer (P3.3) instead of the webview emitter.
- [x] P1.5 `cargo test -p luno-core` green without Tauri linked (313 passed,
  8 ignored; `cargo test --manifest-path crates/luno-core/Cargo.toml`).

### Phase 2 — Models and artwork (portable memory work)

- [x] P2.1 Library model: rows are rebuilt from a generation-guarded snapshot
  only when it changes; the UI keeps the visible `VecModel` (no per-render
  collection clone).
- [x] P2.2 Playlist/queue/selection/search/sort models live in
  `apps/luno-native/src/app.rs` (pure, unit-tested), not in view code.
- [x] P2.3 Artwork pipeline: raw binary (no base64), 256 px rows / 512 px hero,
  32 MiB texture budget with LRU, 24 MiB engine byte cache; decode is cached
  per track (bounded dimensions keep it small); failures degrade to generated
  art.
  *Core slice done*: `ArtworkImage` + `TrackArtwork::artwork_image(id, dim)`
  returns raw bytes (no base64) at 256/512 with a 24 MiB byte-budget LRU
  (`ARTWORK_BYTES_CACHE_BYTES`); small art stays byte-identical. Remaining:
  renderer texture budget + async decode off the UI thread (P3.4).
- [ ] P2.4 Release-on-minimize/background: drop decoded textures, idle
  renderer, keep audio.
- [~] P2.5 Benchmarks: headless RSS floors are measured (release 44.6 MB);
  per-change frame/scroll budgets still need the GUI harness.

### Phase 3 — Slint shell, vertical slice

- [x] P3.1 Window chrome, routing (home/library/collection/song/recent/
  discover/download/transfer/settings/artwork/sync/errors), sidebar, 56 px
  virtualized list.
  *Library surfaces done*: sidebar with All Music / Favorites / every physical
  playlist (counts, selection highlight), 56 px virtualized rows with 40 px
  artwork, scope switch rebuilds rows and the playback context. Routes to
  Downloader/Discover/Settings are still pending (P4).
- [~] P3.2 Transport bar, queue panel, seek/volume/favorite.
  *Controls done*: play/pause, next, previous, now-playing, a click-to-seek
  progress bar with position/duration labels (fed by `PlaybackSnapshot`), a
  volume slider seeded from the engine (`AppState::volume`), and per-row
  favorite stars that update the row and dispatch `ToggleFavorite`, plus the
  queue panel: the last authoritative queue from `PlaybackSnapshot.queue` is
  resolved to titles with the audible row highlighted, and clicking an entry
  plays that queue position. Drag-seek works on the progress bar, and a
  right-click row menu offers Play next / Add to queue (`PlayNext` /
  `AddToQueue`). P3.2b remaining: nothing on the playback surface; context
  menu parity with the web app (playlists, artwork, delete) lands with A3.
- [~] P3.3 Playback wiring through typed commands; now-playing updates.
  Done: row click dispatches `PlayWithContext` over the ACTIVE SCOPE order;
  transport dispatches `Pause`/`Resume`/`Next`/`Previous`; a 150 ms Slint
  timer drains typed `Event`s (`PlaybackSnapshot` → now-playing + playing
  state) and acknowledges them. `bootstrap` now dispatches `LoadSettings`
  against `$HOME/.luno_config.json`, so music root, favorites (13 tracks on
  the owner's library) and volume match the Tauri app. No JSON, no webview.
- [x] P3.4 Artwork surfaces: 40 px row art, 120/200 px heroes, raw-byte
  textures (mosaic surfaces were not part of the shipped web shell).
  *Row artwork done*: each list row resolves a 36 px tile through
  `pure callback artwork-for(id)` → core `track_artwork_image(id, 256)` →
  `slint::Image` RGBA texture, cached in a 32 MiB byte-budget LRU
  (`apps/luno-native/src/artwork.rs`). Mosaics/hero surfaces still pending.
- [~] P3.5 Slice benchmark vs control: headless floors recorded; GUI frame
  budget pending owner run.
  Engine-only baseline measured: `luno-native --self-check` on the owner's
  4,317-track library → 35.6 MB peak RSS, 0.12 s warm start (debug build).
  With the artwork probe (16/20 first rows decoded, 390 KB raw bytes) the
  same headless run peaks at 45.9 MB; loading live settings + favorites +
  artwork bytes peaks at 53.8 MB (debug, no window). Full GUI benchmark
  still requires an owner run.
- [x] P3.6 Headless UI tests (Slint testing harness) + model tests: 33 tests.
  *Foundation proven early (2026-11-24): `i-slint-backend-testing`
  `init_no_event_loop()` instantiates the component with no display and
  `cargo test -p luno-native` runs it green — CI-safe UI wiring tests.*

### Phase 4 — Feature parity slices

- [x] A1 Library: All Music, Favorites, Unsorted, albums, playlists, filter,
  favorites-only, sort, search, duration probing.
  *Done*: search (NFKD case/accent/quote folding over title+artist+album),
  7-way sort cycle (collection, A-Z/Z-A, recent/oldest added, duration,
  longest), Unsorted and album scopes, favorites-only scope. Missing durations
  sort last; probing them on demand is deferred (A1b) since the scanner fills
  them over time.
- [~] A2 Playback: queue (reorderable), skip-back, crossfade, macOS media
  keys/Now Playing. Shuffle/repeat controls, the sleep timer (a web no-op) and
  Windows/Linux media keys remain.
  *macOS done*: `MediaKeys::install` claims MPRemoteCommandCenter and routes
  play/pause/toggle/next/previous into `AppState::handle_media_key` (status-
  aware); the pump publishes throttled `NowPlaying` (title/artist/album/
  duration/elapsed/playing). Windows SMTC and Linux MPRIS remain (P5.2/P5.3).
  Shuffle/repeat/sleep-timer controls still need UI.
- [x] A3 Playlist management: create, reviewed delete, add tracks, artwork
  manager (scan/search/apply), sync URL/log/review/candidates. Rename and
  remove-track have no engine command (web parity has none).
  *Slice done*: New-playlist dialog (`CreatePlaylist`), sidebar right-click →
  delete confirm (`DeletePlaylist`), row menu → "Add to playlist…" picker
  (`AddTracksToPlaylist`), and the LibrarySnapshot refresh loop: any published
  snapshot rebuilds the sidebar, titles/lookup and the visible scope. Engine
  contract has no rename/remove-track commands (web parity has none), so those
  are not pending work. Artwork menu/missing-art search still open (A3b).
- [~] A4 Discovery: Last.fm key, recommendations, previews, save-to-playlist
  (download pipeline), Discover mode.
  *Slice done*: Last.fm key loaded from the app-data `lastfm-key` file during
  bootstrap; Discover route fetches recommendations for the audible track off
  the UI thread (`Command::Discover`, canonical `preview_key`), lists
  title/artist/score, and Save opens the playlist picker → `Command::Save`
  (durable download path). `SaveState` events surface Saved/Failed status.
  Previews (tap/next audio) and Discover mode remain (A4b).
- [x] A5 Downloader: single/CSV/URL queue/playlist sync, progress, retries,
  errors, markers, duplicate handling, transfer of results.
  Sync review done (A5e): summary → issues → "Use local copy" (resolves via
  `PlaylistSyncResolveIssue` with the first local match). Provider candidate
  selection (`PlaylistSyncCandidates`/`SelectSource`) remains as polish.
  *Slice done*: Downloads route with search (`SearchDownloader`, off-thread),
  result list, per-result Download → playlist picker (mode `download`) →
  `StartDownload` with the managed helper and a sanitized filename;
  `JobUpdated` events render state + progress, and completion triggers the
  engine rescan (library refreshes through the snapshot loop).
  A5b done: job rows show a friendly label ("Artist - Title"), live detail
  (current item · finalizing) and progress, with Cancel (`CancelJob`) while
  running and Retry (`RetryDownload`) when failed/cancelled. A5c done: URL
  batches (one per line) validate through `QueueUrls` and run through a
  serialized single-job queue (next job starts on terminal state); filenames
  derive from the URL path and are sanitized. CSV import and playlist sync
  remain (A5d).
- [x] A6 Video: song-page video, two-tier staging, fullscreen, PiP if kept,
  long-upload policy, bounded store. (PiP not carried over; the web shell had
  none either. HD-upgrade hot swap deferred to A6c.)
  *Slice done*: `set_video_runtime` in bootstrap (store + yt-dlp/ffmpeg,
  `LUNO_VIDEO_DIR` override), Video toggle stages the current track
  (`SetVideoMode` + `VideoStage`), `VideoState` drives staging progress /
  Ready / Unavailable, and a native FFmpeg frame decoder renders 480x270 RGBA
  frames into a Slint image at 12 fps (video audio ignored — the engine owns
  playback, matching the web shell's muted <video>).
  A6b done: the decoder starts at the audible position (`-ss`), restarts on a
  >2 s drift (seek/stall), stops while paused (frame kept), resumes on play,
  and restarts on track change; Fullscreen overlay + `VideoFullscreen` wired.
  Only the HD-upgrade revision hot swap remains (the decoder keeps the old
  inode until the next restart, which is harmless).
- [x] A7 Settings: music root, volume, auto-discovery, media keys, video mode,
  YouTube cookies; artwork manager and error log live in their own routes.
  *Slice done*: in-app settings route prefilled from `$HOME/.luno_config.json`
  (music root, volume, auto-discovery, media keys, video mode). Apply persists
  through `SaveSettings` (merge semantics, favorites preserved by the engine),
  then live-applies `RegisterRoot` + rescan, `SetVolume`, `SetVideoMode`; the
  media-keys toggle is live-applied by `save_settings`.
  A7b/c done: YouTube cookies-browser preference (empty = unchanged, `none`
  clears), in-memory error log (bounded 200, Clear), and the artwork manager
  (scan the active scope for missing covers → MusicBrainz candidate search →
  apply embedded art). **Sleep timer is not a parity item**: the web shell
  persists `sleep_timer` in settings but implements no timer; recorded as a
  future product feature, not migration work.
- [~] A8 Transfer: export/import v1, drag/drop destination, round-trip with
  Luno Mobile contract fixtures.
  *UI done*: Transfer route (manifest editor, destination, Export/Preview/
  Apply) wired to `TransferExport`/`TransferPreview`/`TransferApply` off the
  UI thread, with JSON summaries in the status line.
  **BLOCKED (engine bug, not migration):** `TransferExport` fails on this
  library with `invalid tracks[32].ref`: the track id
  `metadata:ｃｈｉｌｌｎｉｇｈｔｓ１９９８:0` contains FULLWIDTH characters, violating the v1
  schema ref pattern `^[A-Za-z0-9._:-]{1,128}$`. Identity key derivation needs
  NFKC folding (the video index already folds fullwidth); that changes ids for
  affected files and needs a migration decision (play-stat keys). Preview/
  Apply are untested live until an exportable manifest exists.
- [x] A9 Home/Recent/Error-log parity: Home summary, Recent (`GetRecent`),
  bounded error log.

### Phase 5 — Platform integration

- [~] P5.1 macOS: Now Playing + MPRemoteCommandCenter done; dock/tray and
  menu commands remain (the web shell had no tray surface either).
  *Now Playing + MPRemoteCommandCenter done* in the native shell; dock/tray
  and menu commands remain.
- [ ] P5.2 Windows: SMTC, taskbar progress, dialogs, registry paths, MSI.
  **Paused by owner decision (2026-11-30)**; compile-level groundwork remains.
  *Audio done (compile-level)*: the shared cpal/symphonia backend is no longer
  macOS-gated; cpal hosts WASAPI on Windows. Runtime output unverified.
- [ ] P5.3 Linux: MPRIS (D-Bus), portals, fonts, AppImage/deb.
  **Paused by owner decision (2026-11-30)**; MPRIS server is implemented and
  compile-verified, runtime validation deferred.
  *Audio done (compile-level)*: same shared backend, cpal host ALSA
  (`libasound2-dev` in CI). Runtime output unverified. MPRIS/portals/packaging
  remain.
- [~] P5.4 Per-OS identity/paths: platform data directories are implemented
  and tested; single-instance behavior remains.
- [~] P5.5 Accessibility: the Slint `accessibility` feature is enabled and the
  custom rows (sidebar, track, queue) expose `accessible-role: list-item` with
  labels/descriptions, so screen readers can read the app; the VoiceOver /
  Narrator / Orca audit (focus order, activation, keyboard-only) is an owner
  run.

### Phase 6 — Release, CI, deprecation

- [~] P6.1 Packaging per OS + signing/notarization; update mechanism.
  *macOS dev bundle done*: `scripts/package-native-app.sh` assembles
  `dist-native/Luno Native.app` (release binary + pinned managed binaries +
  icon), identifier `com.ty.luno.native` so it coexists with the Tauri app,
  ad-hoc signed and verified. Headless smoke from inside the bundle scans
  4,317 tracks using `Contents/Resources/bin` (bundle-first discovery).
  Developer ID signing/notarization, Windows/Linux packaging and the update
  path remain (P6.2+).
- [x] P6.2 CI matrix (macOS/Windows/Linux, Rust stable) + artifact job added in
  `.github/workflows/native-desktop.yml`; unverified until the owner pushes.
- [~] P6.3 Bundle verification: macOS `package-native-app.sh` verifies signature
  and runs a bundled smoke check; `verify-native-binaries.sh` fails closed per
  platform. Per-OS artifact verification still follows provisioning.
- [x] P6.4 Docs updated: AGENTS router, project_brain (two-shell architecture),
  frontend/playback/downloads module docs, release/verification.
- [ ] P6.5 Tauri shell removal + migration note for existing installs.

## Owner gates (the only remaining inputs)

1. **Push the branch.** Activates `.github/workflows/native-desktop.yml`
   (engine matrix, native matrix, artifact matrix). Evidence required: three
   green jobs. Everything Windows/Linux currently claims is compile-level only.
2. **Transfer id decision.** A8's live export fails because a metadata-derived
   track id contains fullwidth characters (`metadata:ｃｈｉｌｌｎｉｇｈｔｓ１９９８:0`),
   violating the shared v1 ref pattern. Choose one:
   - NFKC-fold identity keys (ids change for affected files; play-stat keys for
     those tracks reset; favorites/playlists are path-based and unaffected).
   - Relax the v1 ref pattern in lockstep with Luno Mobile.
3. **GUI validation + budgets.**
   `cargo run --manifest-path apps/luno-native/Cargo.toml`
   Check: visual parity, playback (audio device), video pane, fullscreen,
   previews, downloads, drag/seek, remaining keyboard paths.
   Budgets: record release-build RSS in the table above (idle/browse/playback/
   video/download) and the frame timing; `--self-check --memory-report` gives
   the engine floor (44.6 MB release today).

## Validation plan

- Per item: targeted `cargo test -p <crate>`; UI model tests; screenshot tests.
- Memory: `scripts/bench-memory.sh` (RSS/peak/CPU/frame) on the reference
  library, release builds, same datasets across Tauri control and native app.
- Platform/manual: real HW smoke on macOS; VM smoke Windows/Linux until
  hardware is available (must be reported, not inferred).
- Cross-repo: transfer v1 fixtures from `contracts/library-export/v1/`.
- Canonical gate before completion: `npm run verify`,
  `cargo test --manifest-path src-tauri/Cargo.toml`,
  `cargo test -p luno-core`, native `cargo test`, `npm run build`.

## Decisions

- Toolkit: Slint 1.19.1; femtovg production, software renderer benchmark-only.
- Keep Tauri buildable until P6.5; JSON bridge remains for Tauri + mobile.
- UI logic moves into models; the UI never owns library/queue policy.
- Stage work as vertical slices with measured budgets between slices.


## A10 — Parity gaps (audit of `src/views/` + Shell dialogs, 2026-11-24)

The web shell ships these surfaces the native shell does not have yet:

- [x] Track deletion with final-copy review (`DeleteTracks` + review id) —
      done: row menu → "Delete track…", first request returns the copies,
      "Delete anyway" re-issues with the review id.
- [x] Edit metadata (`EditTrackMetadata`): row menu → dialog.
- [x] Playlist URL setting (`SetPlaylistUrl`): sidebar playlist dialog →
      "Set playlist URL…" (empty clears). Native sync is now self-sufficient.
- [x] Sync log (`PlaylistSyncLog`) — dialog from the sidebar playlist menu.
      Issue candidates: per-issue "Candidates" opens `PlaylistSyncCandidates`
      and "Use this" applies `PlaylistSyncSelectSource`.
- [x] Recent view (`GetRecent`): header entry, rows via `TrackEntry`,
      click-to-play, Clear.
- [x] Home summary: counts + recently played + favorites, shared row map and
      `TrackEntry`; header entry.
- [x] Song page: 200 px hero artwork, title/artist/album, Play, Favorite,
      Edit metadata, Delete, artist/album links. (Video stays a global pane.)
- [x] Playlist delete final-copy review: `DeletePlaylist` result drives the same
      confirm dialog before re-issuing with the review id.
- [x] Per-sync auth — covered by the global Settings cookies-browser field
      (the web dialog only pre-sets that same value before syncing; no separate
      state exists).

## Open risks / blockers

- **Slint license**: GPLv3-or-commercial vs closed distribution (repo has no
  LICENSE file). *Release* gate; does not block development.
- **Slint accessibility maturity** and non-Latin text shaping in the software
  renderer; femtovg avoids the latter.
- **Video decode**: the webview supplied HW decode for free; native needs
  libmpv/FFmpeg/AVFoundation and sync. Memory and per-OS work.
- **Python yt-dlp worker** (53 MB idle) is independent of the UI rewrite;
  removal means replacing yt-dlp compatibility — not on this critical path.
- **Windows/Linux have never been built**; CI matrix, fonts, media keys and
  packaging are net-new.
- **Effort**: 8.6k TSX/TS + 0.9k CSS + 291 frontend tests must be re-expressed;
  multi-month project, tracked here item by item.
- **Transfer v1 ref pattern vs fullwidth track ids** (found 2026-11-24):
  metadata-derived ids can contain fullwidth characters that violate
  `^[A-Za-z0-9._:-]{1,128}$`, so `TransferExport` refuses the whole library.
  Fix requires NFKC folding in identity keys (id churn for affected tracks)
  or a contract relaxation coordinated with Luno Mobile.

## Progress log

Format: `date | item | evidence`. Append only.

- 2026-11-24 | task created | baseline: Tauri ~421 MB across 5 processes
  (owner screenshot); Slint 1.19.1 on crates.io; no LICENSE file in repo;
  toolchain Node 26 / Rust stable; engine 313 lib tests green.
- 2026-11-24 | P0.2 done | Slint 1.19.1 default features verified to include
  `renderer-femtovg` (default) + `renderer-software` (benchmark); pinned in
  `apps/luno-native/Cargo.toml`.
- 2026-11-24 | P0.6 partial | `apps/luno-native` compiles and links the engine
  (`luno_desktop_lib::state::AppState::new`, `library()` snapshot) with **no
  Tauri runtime and no webview**; window launcher left for an owner run.
- 2026-11-24 | P1.2 scoped | engine inventory: 7 Tauri references outside
  `src/main.rs` (six `tauri::http::Response` uses in `video/stream.rs`, one doc
  comment); `AppState::new` is Tauri-free — the core is already portable.
- 2026-11-24 | P3.6 start | headless Slint component test added
  (`apps/luno-native/src/main.rs`, `i-slint-backend-testing`), passing without
  a window server; `cargo test -p luno-native` green.
- 2026-11-24 | P0.1 resolved | Slint Royalty-free 2.0 (LICENSES in the crate)
  allows closed-source desktop apps with the `AboutSlint` widget on an About
  screen (or the Made-with-Slint badge); attribution obligation added to P6.
- 2026-11-24 | P0.3 partial | `accessibility` feature verified in the native
  dependency graph (`accesskit`, `accesskit_winit`, `accesskit_unix`); manual
  screen-reader runs still owner-only.
- 2026-11-24 | P1.1 done | engine moved to `crates/luno-core/src` (git mv),
  `src-tauri` is now a thin shell (`main.rs` + resources + config);
  `apps/luno-native` depends on `luno-core`.
- 2026-11-24 | P1.2 done | `video/stream.rs` returns neutral `StreamResponse`;
  shell adapter builds `tauri::http::Response`; native dependency tree has no
  `tauri` crates.
- 2026-11-24 | P1.5 done | `cargo test --manifest-path
  crates/luno-core/Cargo.toml`: 313 passed, 0 failed, 8 ignored; test-only
  resource paths centralized in `crates/luno-core/src/test_support.rs`;
  CI workflows + docs/AGENTS/project_brain point at the core crate.
- 2026-11-24 | P1.3/P1.4 done | native consumers use typed events/snapshots and
  typed methods; JSON remains only at the Tauri boundary and transfer v1.
- 2026-11-24 | P2.3 partial | `TrackArtwork::artwork_image(track_id, dim)`
  returns `ArtworkImage` (raw bytes, static MIME) at `ROW_ARTWORK_DIM` 256 or
  hero 512, backed by a 24 MiB byte-budget LRU with per-track invalidation;
  `raw_image_from_data_url` keeps small art byte-identical. 3 new tests
  (downscale, byte-identical, eviction); core suite 316 passed.
- 2026-11-24 | P3.1–P3.3 first slice | `apps/luno-native` now opens a real
  library window: Slint `ListView` over 4,317 tracks, click-to-play, transport
  buttons, typed-event pump for now-playing. Headless tests: row mapping,
  missing-root error, model + callback wiring (3 passed). `--self-check` runs
  the engine without a window.
- 2026-11-24 | P3.5 partial | engine-only peak RSS 35.6 MB and 0.12 s warm
  start for 4,317 tracks (debug binary, no UI): the engine is not the memory
  problem; the webview was.
- 2026-11-24 | P3.4 partial | row artwork: `pure callback artwork-for(id)` in
  `ui/main.slint` resolves a 36 px tile from core raw bytes (256 px) via
  `track_artwork_image`, decoded to RGBA and cached in a 32 MiB texture LRU.
  Tests: JPEG decode + texture budget eviction; headless probe decodes 16/20
  first rows of the real library (390 KB raw bytes).
- 2026-11-24 | P3.1/P3.3 update | sidebar scopes (All Music, Favorites,
  63 playlists with counts) drive the list and the playback context; 56 px
  rows with 40 px artwork. `bootstrap` loads `$HOME/.luno_config.json` via
  `LoadSettings` (music root, volume, 13 favorites), so the native shell
  matches the Tauri app's view. 7 native tests; headless peak 53.6 MB.
- 2026-11-24 | P3.2 controls | transport complete except the queue panel:
  click-to-seek progress bar with `m:ss` labels, volume slider (seeded from
  `AppState::volume`), per-row favorite stars (optimistic row update +
  `ToggleFavorite`). 8 native tests (labels, callbacks, model wiring);
  headless peak 53.8 MB on the real library.
- 2026-11-24 | P3.2 queue panel | right-side queue panel (toggle in the
  header) tracks `PlaybackSnapshot.queue` + `current_index`, highlights the
  audible entry, and plays a clicked queue position via `Command::Play`.
  9 native tests (queue row resolution incl. unknown ids, index callback).
  Headless peak 54.0 MB.
- 2026-11-24 | P3.2b done | drag-to-seek via `pointer-event` (press and move),
  and a right-click row menu (scrim + card) dispatching `PlayNext` /
  `AddToQueue`. Headless test covers the menu callback; 9 native tests green;
  headless peak 54.2 MB.
- 2026-11-24 | A3 slice | playlist create/delete/add wired with modals
  (`CreatePlaylist`, `DeletePlaylist`, `AddTracksToPlaylist`); LibrarySnapshot
  events now refresh sidebar scopes, lookups and the active scope. New
  integration test proves playlist creation republishes the snapshot with the
  new playlist (10 native tests green). Headless self-check 53.6 MB.
- 2026-11-24 | A1 done | search box (folding, per-scope), 7-way sort cycle with
  status line ("N of M tracks · sort"), Unsorted scope, album scopes. 13 native
  tests (folding, sort ordering incl. missing-last, album/unsorted grouping,
  search/sort callbacks). Real library: 66 scopes (63 playlists, 0 albums —
  the scanner carries no album tags), 55.5 MB debug peak.
- 2026-11-24 | A2/P5.1 macOS | media keys claimed via
  `MediaKeys::install` → `AppState::handle_media_key`; Now Playing published
  with title/artist/album/duration/elapsed/playing, throttled (track/state
  change or ≥5 s drift). Pure `media_snapshot`/`should_republish` helpers are
  tested; 14 native tests green; headless peak 54.8 MB.
- 2026-11-24 | A7 slice | settings route (library ⇄ settings) with music root,
  volume, auto-discovery, media keys and video mode; `load_preferences` reads
  the live config with safe defaults (media keys on). Apply persists and
  live-applies root/volume/video mode; 15 native tests green (preferences +
  settings callbacks). Headless peak 55.3 MB.
- 2026-11-24 | A4 slice | Discover route + recommendations list + save-to-
  playlist picker. Live evidence from the native binary: 4 recommendations
  for Bonobo — Kong (and 0 for an obscure first track, matching Last.fm's
  data). 18 native tests (payload parsing, preview-key parity, callbacks).
- 2026-11-24 | A5 slice | Downloads route: managed-binary discovery (dev +
  bundle paths), search, download-to-playlist through the durable helper,
  live job rows from `JobUpdated`. Live evidence from the native binary:
  `search: 3 results for "Bonobo Kong"`. 19 native tests (filename
  sanitization, search/job models, download-mode picker).
- 2026-11-24 | A4b done | recommendation auditioning: Play per row, toolbar
  Prev/Next/Stop, preview status from `PreviewSnapshot`. Staging evidence:
  `preview prepare: active=true prepared=2 unavailable=0` (with
  `LUNO_PREVIEW_DIR` pointing at a writable dir; the default `~/.luno_previews`
  is blocked inside the agent sandbox only). 20 native tests.
- 2026-11-24 | A4c done | Discover mode: toggle (DiscoverEnable with seeds),
  Play→DiscoverSelect, Prev/Next→DiscoverAdvance/Previous, Stop→DiscoverDisable;
  DiscoverSnapshot drives the toggle + status line. 21 native tests.
- 2026-11-24 | A8 partial + blocker | Transfer route wired and tested
  (callbacks, manifest editor, destination). Live export fails on the owner's
  library: a fullwidth-character track id violates the shared v1 ref pattern —
  an engine identity-normalization issue, flagged for a separate decision.
- 2026-11-24 | A6 slice | native video: staging wired through
  `set_video_runtime`, selector-driven `VideoStage`, and an FFmpeg frame
  decoder (480x270 RGBA, 12 fps, `-re`) rendering into a Slint image. Live
  evidence: `video check: staged .../current-GU2PAYSDEMg.mp4` + `decoded
  518400 bytes`. 22 native tests (incl. a real clip decode). Sync/fullscreen
  remain (A6b).
- 2026-11-24 | A6b done | video follows audio: `-ss` start at the audible
  position, restart on >2 s drift, stop while paused (frame retained), resume
  on play, restart on track change; fullscreen overlay + `VideoFullscreen`.
  23 native tests; live re-check `staged …GU2PAYSDEMg.mp4` + `decoded 518400
  bytes`.
- 2026-11-24 | A5b done | job detail (current item/finalizing), friendly
  labels, Cancel/Retry controls wired to `CancelJob`/`RetryDownload`;
  `job_detail`/`job_terminal`/`job_retryable` helpers unit-tested. 24 native
  tests.
- 2026-11-24 | A7b partial | cookies-browser setting plumbed through
  `SaveSettings` (`cookie_browser_choice` semantics tested) and an error-log
  route fed by `Event::Error` (cap 200, Clear). 24 native tests.
- 2026-11-24 | A7c artwork manager | Artwork route: scan the active scope
  (`missing_artwork_tracks`), search MusicBrainz (`search_artwork_candidates`),
  apply a candidate (`apply_artwork_candidate`); all off-thread with status.
  Live scan evidence: 0/200 sampled tracks missing embedded art (library is
  well-tagged, so the provider path is covered by core tests). 25 native tests.
- 2026-11-24 | A5c URL batch | paste-a-list URL downloads via `QueueUrls` +
  a serialized job queue (single active job, friendly labels, per-URL
  sanitized filenames). 26 native tests (`url_download_filename` edge cases,
  URL input property).
- 2026-11-24 | A5d CSV + sync trigger | CSV parser (headers, RFC-4180
  quoting, Spotify-URI rejection) + queueing, and a "Sync playlist now" action
  from the sidebar dialog. 27 native tests. Sync review UI remains (A5e).
- 2026-11-24 | A5e done | Sync-review route: `PlaylistSyncReviewSummary` →
  `PlaylistSyncIssues` → resolve to the first local match
  (`PlaylistSyncResolveIssue`), with reasons, match counts and retry flags.
  28 native tests (payload parsing incl. unknown fields, callbacks).
- 2026-11-24 | P5.2/P5.3 audio | the cpal/symphonia backend and the pure-Rust
  Opus adapter are now compiled on every platform (the backend used no Apple
  APIs, only a module gate); cpal supplies CoreAudio/WASAPI/ALSA. The silent
  stub is deleted. macOS: 316 engine tests + 28 native tests + Tauri shell
  check green. Windows/Linux runtime output awaits CI/real hardware; Linux CI
  installs `libasound2-dev`.
- 2026-11-24 | P6.1 macOS bundle | `package-native-app.sh` builds and signs
  `dist-native/Luno Native.app` (146 MB with the pinned media binaries),
  identifier `com.ty.luno.native`, ad-hoc signature verified; bundled
  headless self-check passes and resolves `Contents/Resources/bin` first
  (managed-binary discovery reordered bundle-first; yt-dlp worker configured).
- 2026-11-24 | P5.4 portable layouts | `package-native-portable.sh` assembles
  Linux/Windows folders (binary, empty `bin/`, README, Linux `.desktop`) and
  refuses to ship the pinned macOS binaries cross-platform; macOS still
  delegates to the `.app` script. Per-platform pinned binaries, MSI/deb/
  AppImage and signing remain.
- 2026-11-24 | verification sweep + flake fix | Full gates re-run: engine 316,
  native 29, `npm run verify` 291, `npm run build`, Tauri shell check.
  Found a racy engine test
  (`editing_the_queue_exits_discover_and_keeps_the_physical_edit`): it removed
  the queue's last index, which is sometimes a TEMPORARY recommendation the
  engine correctly refuses to edit ("temporary recommendations cannot be
  edited in the queue"). The test now removes the physical replacement track
  by id; 5/5 runs green, full suite 316.
- 2026-11-24 | P5.5 platform pinning | windows/linux manifests added as
  fail-closed `unprovisioned` templates (native helper + pinned ffmpeg/yt-dlp/
  worker still required), and `scripts/verify-native-binaries.sh` verifies a
  bin dir against the platform manifest (sha256, exec bit, onedir entry point);
  portable packaging now verifies before copying. Evidence: macOS verifies
  (incl. the onedir worker), windows/linux refuse with the reason.
- 2026-11-24 | native download helper | `crates/luno-download-helper` ports the
  POSIX shell helper (identical yt-dlp argument vector, preview byte counters,
  staging + single-output move, inherited stdout, symlink refusal). 6 contract
  tests against a stub yt-dlp; the macOS bundle now ships the Rust binary.
  Live parity run: `exit=0`, M4A with aac audio + mjpeg artwork, 2
  `LUNO_PROGRESS=` lines parsed. The shell script stays for legacy Tauri
  bundles. Remaining Windows gap narrows to pinned yt-dlp/ffmpeg/worker builds.
- 2026-11-24 | A5 end-to-end proof | `--download-check` builds a throwaway
  music root, runs the real queue → native helper → promotion → rescan, and
  reports the result. Live: `job=Succeeded file=11087385 bytes`, then
  `library 1 tracks`. The download pipeline now has the same live proof as
  video/preview/discovery.
- 2026-11-24 | A1 artist/album detail | collection pane: right-click a row →
  "Go to artist"/"Go to album" filters the library projection, shows a header
  with Play (PlayWithContext with the filtered context) and a numbered track
  list. `collection_matches` is pure/tested (case-insensitive, kind-scoped).
  Live: `collection: 13 tracks for artist="Abstract"`. 30 native tests.
- 2026-11-24 | A2 queue reorder | queue rows gain ↑/↓ controls wired to
  `ReorderQueue` with adjacent bounds computed by the pure, tested
  `reorder_target` (edges and stale indexes are no-ops). 31 native tests.
- 2026-11-24 | A1 collection hero | the artist/album pane shows the first
  row's artwork at 120 px (reusing the existing 32 MiB artwork texture budget)
  beside the title/count. Clickable artist/album text is done too: the library
  row was extracted into a `TrackEntry` component so the metadata text has its
  own hit targets (with hover feedback) while the rest of the row still plays
  and right-click opens the menu. 31 native tests.
- 2026-11-24 | A1 clickable metadata | library rows extracted into
  `TrackEntry`: clicking the artist name opens the artist collection, the album
  name the album, the rest of the row plays, right-click opens the menu. Also
  removed three unused module-model clones. 31 native tests.
- 2026-11-24 | P5.2/P5.3 media-key seam | media keys moved behind
  `apps/luno-native/src/media_keys.rs`: macOS installs the engine handler and
  the shell shows "Media keys: active"; Windows/Linux return an explicit
  "unavailable" with the integration points documented (SMTC message window,
  MPRIS/zbus). Settings shows the status, so the gap is truthful. 32 native
  tests.
- 2026-11-24 | A10 audit + track deletion | audited `src/views/` and the Shell
  dialogs against the native shell and recorded the gaps (A10). Implemented
  track deletion with the engine's final-copy review: row menu → Delete track…
  → copies listed → Delete anyway re-issues with the review id. 32 native
  tests.
- 2026-11-24 | A10 URL + metadata | playlist URL dialog (SetPlaylistUrl; empty
  clears) makes native sync self-sufficient, and row menu → Edit metadata
  opens a prefilled artist/title dialog that dispatches EditTrackMetadata off
  the UI thread. 32 native tests.
- 2026-11-24 | A10 playlist review + sync log | playlist deletion now honors
  the final-copy review (confirm dialog, reviewed re-issue), and the sidebar
  playlist menu opens the sync log (`PlaylistSyncLog`, newest first). 32 native
  tests.
- 2026-11-24 | A10 recent view | "Recent" route: `GetRecent` resolved against
  the library snapshot, rendered with the shared `TrackEntry` (click to play,
  artist/album links, row menu) and a Clear action. 32 native tests.
- 2026-11-24 | A10 song page | row menu → "Song page": 200 px hero art,
  metadata, and the track's actions reusing the existing callbacks (Play,
  Favorite, Edit metadata, Delete, artist/album links). 32 native tests.
- 2026-11-24 | A10 sync candidates | sync-review issues gain "Candidates"
  (`PlaylistSyncCandidates`) and "Use this" (`PlaylistSyncSelectSource`), both
  off the UI thread. Per-sync auth is covered by the existing global
  cookies-browser setting (the web dialog only pre-sets it). 32 native tests.
- 2026-11-24 | A10 home | Home pane: library/playlist/favorite counts,
  recently played (top 10) and favorites, using the shared row map and
  TrackEntry; header entry. A10 parity audit is now fully closed. 32 native
  tests.
- 2026-11-24 | P0.4 instrumentation | `--memory-report` prints the real process
  RSS (macOS mach_task_basic_info, Linux /proc/self/statm; Windows returns None
  until P5.2). Headless floors after scanning 4,317 tracks: **44.6 MB release**,
  54.0 MB debug. These exclude the window/GPU, so the 80 MB idle budget still
  needs the owner's GUI run, but the engine+model baseline has headroom.
- 2026-11-24 | packaging truth-up + sweep | the Windows/Linux manifests now
  name the native Rust helper (`luno-download-helper[.exe]`) instead of a shell
  port; the remaining provisioning blockers are pinned ffmpeg/yt-dlp/worker
  builds. Bundled macOS app rebuilt with the memory instrumentation and the
  native helper: 44.2 MB resident headless from inside the bundle, 4,317 tracks.
  Full gate receipt: engine 316, native 33, helper 6, `npm run verify` (docs
  check OK), `npm run build`, Tauri shell check.
- 2026-11-24 | checklist reconciliation | re-read the whole checklist against
  the tree: 31 items done, 21 partial, 14 open (platform/accessibility/release
  and the three owner gates). Added a status snapshot and an explicit "Owner
  gates" section with the exact commands and evidence each gate needs.
- 2026-11-24 | first-run onboarding | `bootstrap_windowed` keeps the window
  open when no music root is configured (first run / broken config) instead of
  exiting; the library route shows an empty state with "Open Settings" and
  `library_empty` tracks the snapshot. Evidence: with an empty HOME the binary
  prints `self-check ok: 0 tracks` + `library-empty: true`; normal run prints
  4,317 + false. 33 native tests.
- 2026-11-24 | P5.5 a11y labels | custom rows carry `accessible-role:
  list-item` with label/description (sidebar label + count, track title +
  artist/album, queue title + artist). Screen-reader activation/focus order
  still needs the owner audit. 33 native tests.
- 2026-11-24 | bundled-app end-to-end | rebuilt the dev bundle with the latest
  shell, then ran the probes FROM INSIDE the .app (bundled resources/bin):
  `download check: job=Succeeded file=11087385 bytes` + `library 1 tracks`;
  `preview prepare: active=true prepared=2 unavailable=0`; artwork 0/200
  missing; `video check: staged …/current-GU2PAYSDEMg.mp4` + `decoded 518400
  bytes`. The shipped artifact works with its own helper and media binaries.
- 2026-11-30 | CI green + A8 unblocked | pushed and fixed the cross-platform
  compile failures the runners exposed: ALSA/pkg-config for the engine job,
  macOS-gated audio/volume/playback-status state lifted, `macos-latest` runner
  labels, an executable bit for `scripts/ci-run.sh`, and one macOS-only
  Discover-Next test gated. Final run: **all nine jobs green** (engine/native/
  artifacts on macOS, Ubuntu, Windows). Transfer option A shipped: NFKC id
  folding + contract-safe ref canonicalisation; `TransferExport` now produces
  1,321,852 bytes for 4,339 tracks.
- 2026-11-30 | window activation | `cargo run` launches a bare binary, so
  macOS could leave the window behind Terminal. The shell now activates
  NSApplication after `show()` and logs `(visible: true/false)`, making a
  no-window report diagnosable from the first three log lines.
- 2026-11-30 | CI artifacts | each platform artifact now ships the release
  shell **and** the native download helper (macOS 13.3 MB, Ubuntu 17.1 MB,
  Windows 12.2 MB) built in the same job; managed media binaries stay out
  until provisioned. Run 9/9 green, including the window-activation commit.
- 2026-11-30 | first visual pass | captured the real window (`screencapture -l`)
  and fixed what it showed: the root had no intrinsic preferred size (window
  opened at 500x500) — now 1180x720; the twelve header buttons
  overflowed at 1180 px, so navigation moved to a compact strip (Home/Library/
  Recent/Discover/Downloads/Transfer/Sync review/Artwork/Errors/Settings/Video)
  under the scope row. Still open: the row's artist line renders detached from
  the title (Slint layout), and the album column is empty for the sampled
  tracks (album tag genuinely empty).
- 2026-11-30 | row layout + flake | track rows now place title/artist at fixed
  offsets (the cross-axis `alignment: center` had pulled the artist line away)
  and the album cell fills the row height; added
  `scripts/capture-native-window.sh` for window-only visual reviews. Also
  raised a 100 ms receive timeout in the downloader-coordinator test that
  flaked on a loaded Linux runner. CI 9/9 green after both changes.
- 2026-11-30 | headless UI renderer | `apps/luno-native/src/bin/render_ui.rs` +
  `scripts/render-native-ui.sh` render the real Slint component to a PNG with
  the software renderer — visual review without a window server. The snapshot
  confirms the row fix (artist under title, album right) and the compact nav
  strip fitting at 1180 px; standard widgets follow the system scheme, so
  snapshots show light buttons while the app follows the dark system theme.
  CI 9/9 green on 585da0ea.
- 2026-11-30 | platform media policy | the status-aware transport mapping moved
  to a platform-neutral `AppState::media_playback_command` /
  `handle_media_command` (macOS `handle_media_key` now delegates), with a test
  matrix covering Toggle/Play/Pause/Next/Previous/Stop against
  Playing/Paused/Stopped. This is what SMTC and MPRIS will call.
  MPRIS finding: `mpris-server`'s ready-made `Player` has no runtime setters
  for metadata/playback status after `build()` (only `set_position`), so a
  real implementation must use the manual `Server` + `PlayerInterface` route
  with dynamic state; recorded before writing unverifiable async code.
- 2026-11-30 | helper test robustness | the download-helper contract tests
  copied the helper per test and executed it immediately, which is flaky on
  Linux (ETXTBSY / not-yet-visible copies). One atomically-renamed copy per
  test process is shared, the stub directory is on PATH for yt-dlp discovery,
  and spawn failures retry briefly. Also ungated the platform media policy
  (a leftover macOS attribute had hidden it from the CI compile gates).
- 2026-11-30 | provisioning tooling | `scripts/provision-native-binaries.sh`
  stages a platform's pinned binaries with sha256 verification and refuses
  unprovisioned manifests, missing pins and hash mismatches (happy path,
  unprovisioned-refusal and tamper-refusal all exercised). The portable layout
  script accepts `--helper` so Windows/Linux layouts ship the native download
  helper; verified in the Linux layout's `bin/`. Per-platform *inputs* remain
  the only blocker for real Windows/Linux packages.
- 2026-11-30 | coordinator race | the downloader-coordinator test collected
  events only up to the first Cancelled, but Cancelling/Cancelled can arrive in
  either order — it now drains until both are seen or 5 s pass. CI 9/9 green on
  50fb1fba. Also: MPRIS is deferred to the manual `Server` implementation
  (ready-made `Player` cannot update metadata after build); provisioning
  tooling and helper-aware layouts landed (see above).
- 2026-11-30 | Linux MPRIS | `crates/luno-core/src/platform/mpris.rs` implements the
  MPRIS2 server manually (`Server` + `RootInterface`/`PlayerInterface`, since the
  ready-made `Player` cannot update state after `build()`), publishing
  PlaybackStatus/Metadata through `PropertiesChanged`. The shell installs it on
  Linux, maps transport calls to engine commands, and mirrors the playback
  snapshot into it (same throttle helper as macOS). Deps are Linux-only.
  Compile-checked locally for the publish hook (`luno-linux-preview` feature)
  and by the Linux CI job; D-Bus behaviour needs a Linux desktop.
- 2026-11-30 | pane visual audit | the renderer now snapshots every route
  (`render_ui <png> <route>`: library/discover/download/settings/queue/artwork/
  sync/transfer). The Downloads pane had its two lists overlapping the sections
  below (unbounded ListViews) — results/jobs now have explicit heights and the
  Download/Cancel/Retry buttons are width-bounded. Settings and the queue render
  cleanly. Removing the wrapper's min sizes also fixed a Slint build error
  (height + min-height cannot coexist).
- 2026-11-30 | discover/artwork snapshots | the route snapshots showed layout
  stretch bloating Discover's Play/Save to half the pane and misaligning the
  artwork actions. Both panes now place text and actions absolutely (title left,
  score/actions right, fixed 30 px buttons), and the artwork header is a
  title/status block with a right-aligned Scan button. Verified by re-rendering
  both routes; transfer and settings were already clean.
- 2026-11-30 | song/dialog snapshots | the song page stretched each line across
  the pane (vertical layout stretch) and every dialog used a fixed 190 px panel,
  so multi-line dialogs (delete review, edit metadata, sync candidates) drew
  their buttons outside the panel. The song layout is top-aligned and each
  dialog kind gets a fitting height; verified by rendering song, delete-review,
  edit-metadata, playlist-url and sync-candidate states. Home/Recent render
  cleanly.
- 2026-11-30 | playing/video snapshots | the playing-state snapshot showed the
  progress bar collapsed and the transport controls jammed against the title:
  the player-bar rows used `alignment: start`, which disables the stretch the
  progress bar and now-playing title rely on. Removing it restored a full-width
  progress track (green fill at 42%), right-aligned controls and the queue panel
  highlight. The video pane renders a letterboxed frame, status and fullscreen
  button.
- 2026-11-30 | bundle re-verification + CI snapshots | rebuilt the dev bundle
  after all UI changes and re-ran the bundled probes: download 11,087,385 bytes
  + rescan, previews prepared=2, video staged + 518,400-byte frame, 43.9 MB
  headless RSS. The CI native job now renders six UI snapshots with the software
  renderer and uploads them as `luno-ui-snapshots-<os>` artifacts, so layout is
  reviewable straight from a run.
- 2026-11-30 | snapshot-all + SMTC plan | `render_ui --all <dir>` (and the
  script's passthrough) writes all 18 route/dialog/video snapshots in one run.
  Documented the Windows SMTC implementation plan in `docs/modules/playback.md`:
  interop activation, message-only HWND thread, capabilities, event tokens,
  metadata/timeline publishing, the existing publish hook, and the PowerShell
  `Windows.Media.Control` verification surface.
- 2026-11-30 | settings round-trip | added `settings_round_trip_through_disk`
  (engine save → fresh engine load → roots + parsed file values) and a
  cross-layer `shell_preferences_agree_with_engine_persisted_settings` (engine
  writes, `app::load_preferences` reads the same volume/root/flags/cookies).
  Engine 320 tests, native 34.
- 2026-11-30 | batch download tests | the URL/CSV batch paths now go through
  pure helpers (csv_downloads / url_downloads) that are unit-tested for order,
  source construction, filename derivation and dropping title-less rows, and
  the pick handler consumes them (the tested code is the production path).
  Native 35 tests.
- 2026-11-30 | collection/sync snapshots | both panes still suffered the
  layout-stretch problem: tall Play/Back buttons in the collection header and
  half-pane Candidates/Use-local-copy buttons in sync review. Their headers and
  rows are now absolutely placed (fixed 30 px actions, right-aligned), and the
  edit-metadata dialog no longer repeats its title as body text. Re-rendered to
  confirm.
- 2026-11-30 | clippy pass (native) | applied the mechanical clippy fixes to
  the native shell (sort_by_key, redundant closures, needless conversions) and
  annotated the platform-dead items (Status::Unavailable, the Linux-only
  publish hook). Native clippy now reports only one type-complexity hint.
  Backlog: core still has ~60 stylistic clippy hints (type complexity, argument
  count, redundant closures) — deferred as a separate cleanup, not migration
  scope.
- 2026-11-30 | macOS-only scope | owner paused Windows/Linux; added the M1–M6
  macOS finishing plan, `docs/verification/live-pass.md` (functional checklist +
  budget table + reporting), and a CI signing scaffold: the bundle job imports a
  Developer ID certificate and signs/notarizes/staple when the APPLE_* secrets
  are configured, otherwise it keeps the ad-hoc development signature. Also
  fixed the legacy Tauri release workflow's unsupported macos-14 label.
- 2026-11-24 | P0.4 partial | `scripts/bench-memory.sh` added (RSS min/avg/max
  + CPU + optional `footprint`); cannot be self-tested inside the agent
  sandbox because `ps` process enumeration is denied there — owner run needed.

## Completion

- [ ] Acceptance criteria satisfied — **blocked on owner gates** (push, transfer
      decision, GUI parity + budgets). Everything automatable is green.
- [x] Cumulative validation passed — engine 316, native 33, helper 6,
      `npm run verify` 291 + docs check, `npm run build`, Tauri shell check,
      bundled macOS app smoke + memory report.
- [x] Canonical durable truth updated — `AGENTS.md` (two shells, router,
      commands), `project_brain.md` (engine/shell split, native shell section),
      `docs/modules/frontend.md`, `docs/modules/playback.md` (media-key seam),
      `docs/modules/downloads-discovery.md` (native helper), `docs/release/`,
      `docs/verification/`, `docs/decisions/native-shell-cutover.md`.
- [x] Future work transferred — the remaining platform/release items and the
      three owner gates are recorded in this file ("Owner gates").
- [x] Final Git state reviewed — clean tree; 54 commits since the plan commit;
      115 files changed (+18.1k/−0.3k) for the native shell, engine split,
      helper port, packaging, CI and docs.

### Handoff (2026-11-24)

Migration status: **code-complete for parity; pre-cutover.** The native shell
covers every audited web surface, the engine is UI-independent, and the
automated gates are green. Remaining work needs hardware, credentials, or a
product decision:

1. Push → CI matrix (`native-desktop.yml`) proves Windows/Linux compilation,
   artifact builds, and the helper tests on all three runners.
2. Transfer decision → NFKC-fold ids or relax the v1 ref pattern with Mobile;
   then `--transfer-export` and a live transfer round-trip can be validated.
3. GUI runs → visual parity, media-key/Now Playing behaviour, and release-build
   budgets (the 44.6 MB headless floor is the baseline).
4. Platform/release → SMTC/MPRIS implementations, per-platform pinned binaries
   and worker builds, MSI/deb/AppImage, Developer ID signing/notarization,
   auto-update, then the `com.ty.luno` cutover per the decision record.
