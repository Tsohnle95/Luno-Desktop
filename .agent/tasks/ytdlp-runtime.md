# Task: yt-dlp temp containment + persistent worker (Option B)

Status: ACTIVE
Goal id: goal-9bcf9a1f-3bb7-4367-8239-39a157747df2

## Objective
1. Remove the leaked yt-dlp `_MEI*` extraction trees (~89 dirs / 5.3 GB).
2. Contain the leak at the source so a killed helper can never leave extraction
   garbage again.
3. Ship Option B: a persistent yt-dlp worker (one long-lived process per
   session) so video staging pays Python startup once instead of ~4.5 s per
   invocation, with a safe fallback to today's one-file CLI.

## Measured facts (2026-11-20, this machine)
- Bundled yt-dlp `2026.08.19`, universal2, PyInstaller one-file.
- `yt-dlp --version`: 4.45-4.77 s wall (0.65 s user, 0.30 s sys).
- Bootloader extracts 157 files / 57-72 MB in ~0.32 s; Python child ~3.6 s.
- Fresh-inode dylib validation: 0.17-0.18 s every run; stable path: 0.19 s
  first, 0.02 s after. One-file throws the tree away per launch.
- Killed helpers (SIGTERM->SIGKILL in `process/child.rs`) leave the tree:
  89 dirs / 5.3 GB currently in `$TMPDIR`.
- App currently running (pid was 63241 during planning); verify before deleting.
- Available here: macOS arm64, Python 3.9.6 (CLT) and DSH Python 3.12, pip,
  network to pypi.org (200). No PyInstaller yet.
- `release-input/bin/` is gitignored. `src-tauri/resources/bin/*` is ignored
  except `.gitkeep` and `luno-download-helper`. Pinned manifest:
  `release/desktop-binaries.json`; provisioning: `scripts/provision-desktop-binaries.sh`.

## Design decisions
- Worker protocol: newline-delimited JSON over stdin/stdout. stdout carries ONLY
  protocol lines; all yt-dlp logging goes to stderr.
  Requests: `{"id","op":"search","query"}`, `{"id","op":"download","url",
  "destination","ladder","ffmpeg_dir"}`, `{"id","op":"cancel"}`, `{"op":"shutdown"}`.
  Events: `{"op":"ready","version","yt_dlp"}`, `{"id","event":"progress",
  "downloaded","total"}`, `{"id","event":"done","path"}`, `{"id","event":"error",
  "message"}`, `{"id","event":"cancelled"}`.
- Worker artifact: PyInstaller `--onedir` app `luno-ytdlp-worker` embedding
  yt-dlp at the pinned version. Startup is paid once per process; stable files
  reuse OS validation caches (~0.02 s/module after first run).
- Worker is optional at runtime: absent/unverifiable -> existing CLI paths keep
  working. Never download a worker at runtime.
- Worker is used first by the VIDEO pipeline (search + download). The download
  helper workflow (`luno-download-helper`) is out of scope for this round.
- Transport/playback must not change behavior. Surface gating stays.

## Checklist

### P0. Delete leaked extraction trees (user approved)
- [x] P0.1 Confirm no `yt-dlp`/`ffmpeg` child running and app state is safe.
      (The app was mid-download; two live helpers existed, so live trees were
      excluded via lsof instead of deleting blindly.)
- [x] P0.2 Snapshot count/size of `$TMPDIR/_MEI*` (89 dirs, 5.3 GB).
- [x] P0.3 Removed 88 stale dirs; preserved the one live tree.
- [x] P0.4 After: 1 dir (72 MB, live download). Freed ~5.2 GB.

### P1. Contain child temp dirs (fixes the leak forever)
- [x] P1.1 `process/child.rs`: `IsolatedTemp` guard, `set_child_temp_root`,
  `child_temp_root`, `isolate_child_temp` (sets TMPDIR/TMP/TEMP), Drop deletes
  the tree; verified the bundled yt-dlp honors TMPDIR (extraction appears in
  the private dir).
- [x] P1.2 `process/supervisor.rs`: every `run_process` spawn gets a private
  labeled temp dir held until the child is reaped (success/timeout/cancel).
- [x] P1.3 All raw spawn sites isolated: `video/runtime.rs` (search x1,
  download x1, ffprobe x1, ffmpeg x1), `runtime/preview_worker.rs` (helper,
  ffmpeg), `download/workflows.rs` (helper), `download/search.rs` (probe,
  search), `preview/save.rs` (ffmpeg).
- [x] P1.4 `main.rs` sets root to `<app cache>/child-tmp` and sweeps trees older
  than 24 h at startup (logs the count).
- [x] P1.5 Tests: normal exit, timeout, cancellation cleanup + sweep threshold
  (`process::child::temp_isolation_tests`).
- [x] P1.6 Rust gate passed (292 tests, 7 ignored). Committed.

### P2. Benchmark harness (baseline + regression guard)
- [ ] P2.1 `scripts/bench-ytdlp.sh` (or ignored Rust test) measuring:
  CLI `--version` x3 (cold/warm), worker `--version` x3, one worker search,
  one worker download (optional, needs network), temp-dir leak count.
- [ ] P2.2 Record baseline numbers in this file and the release docs.
- [ ] P2.3 Startup budget: warm worker `--version` < 500 ms; worker job
  overhead < 300 ms (excluding network). Enforce in release verification when
  the artifact is present.

### P3. Worker artifact (build + pin)
- [ ] P3.1 `tools/ytdlp-worker/worker.py` implementing the protocol above
  (search via `ytsearchN:`, download with format ladder, progress, cancel,
  shutdown). All yt-dlp output to stderr; protocol JSON only on stdout.
- [ ] P3.2 `tools/ytdlp-worker/requirements.txt` pinning `yt-dlp==2026.08.19`
  and `pyinstaller==<pinned>`; `build_worker.sh` creates a venv, builds
  `--onedir`, zips to `release-input/bin/luno-ytdlp-worker.zip`, prints
  sha256 + byte size + embedded yt-dlp version.
- [ ] P3.3 `tools/ytdlp-worker/tests/test_worker.py` with mocked `YoutubeDL`
  (protocol, search parsing, cancel, error); run in build script.
- [ ] P3.4 Build the artifact locally; verify `--version`, warm start, search
  (network) and cancel; record numbers.
- [ ] P3.5 Worker must set/accept isolated TMPDIR (P1 helper) and must not
  write outside its destination/temp roots.

### P4. Rust worker client
- [ ] P4.1 `process/ytdlp_worker.rs`: discovery of
  `<managed>/luno-ytdlp-worker/luno-ytdlp-worker`, spawn with isolated temp,
  ready handshake + version check, request ids, event reader thread, per-op
  timeouts, cancellation, crash detection and restart.
- [ ] P4.2 Public API: `search(query, cancel) -> Vec<VideoCandidate>`,
  `download(url, destination, ladder, progress, cancel) -> Result<(), String>`,
  `shutdown()`. No blocking the UI thread; no unbounded queues.
- [ ] P4.3 AppState ownership: lazily start on first video op; expose handle to
  `video::runtime`; shut down with app shutdown; restart after crash.
- [ ] P4.4 `executables.rs`: new `ExecutableKind::YtdlpWorker` (directory entry,
  not a flat binary) + discovery only when present/executable; never PATH.

### P5. Integrate with the video pipeline (with fallback)
- [ ] P5.1 `video/runtime.rs::yt_search_cancellable` uses the worker when
  available; parse to `VideoCandidate`; fall back to CLI on worker absence.
- [ ] P5.2 `download_ladder` uses the worker when available; map progress
  events and cancellation; fall back to CLI only when no worker is present
  (a mid-job worker crash surfaces like a failed candidate, never a hang).
- [ ] P5.3 Keep `helper`-path discovery untouched for other consumers; worker
  presence is independent.
- [ ] P5.4 Logging: one line when the worker starts (version) and one on
  restart; no per-job stdout noise.

### P6. Tests
- [ ] P6.1 Rust fake-worker script + tests: ready handshake, search results,
  download progress/done, error, cancel, crash -> restart, timeout, fallback.
- [ ] P6.2 Existing video tests still pass with the fake yt-dlp CLI (worker
  absent).
- [ ] P6.3 Leak regression: a worker/helper killed mid-run leaves no dirs under
  the shared temp root.
- [ ] P6.4 Full Rust gate.

### P7. Release/provisioning/docs
- [ ] P7.1 Manifest: `release/desktop-binaries.json` worker entry
  (`kind: onedir-zip`, version, sha256, architectures actually built).
- [ ] P7.2 `scripts/provision-desktop-binaries.sh`: unpack+verify the worker zip
  into `src-tauri/resources/bin/luno-ytdlp-worker/`; version + sha256 checks;
  fail closed.
- [ ] P7.3 `scripts/verify-desktop-bundle.sh`: worker presence/version/hash.
- [ ] P7.4 Docs: `docs/release/desktop.md` (artifact, build, startup budget,
  signing/licensing, fallback), `docs/modules/playback.md` (worker lifecycle,
  staging latency), `docs/modules/downloads-discovery.md` (binary resolution),
  `docs/verification/desktop.md` if gates change.
- [ ] P7.5 Note Intel/universal2 status honestly; arm64-only artifact must fall
  back on x86_64 until a universal build exists.

### P8. Validation & completion
- [ ] P8.1 Benchmarks vs baseline (warm startup, staging latency, zero leak).
- [ ] P8.2 Real-library end-to-end: song page stage on a real track; skip
  during staging; leave song page (cancel) - no leaked dirs.
- [ ] P8.3 Canonical gates: `npm run verify`, `cargo test`, `npm run build`.
- [ ] P8.4 Diff review; commit phases; delete this task file; update goal.

## Open risks / notes
- PyInstaller builds are not bit-reproducible; the release owner must supply
  the reviewed zip (same policy as the current pinned binaries). The manifest
  records the build recipe and hash.
- Universal2 needs a universal Python; if only arm64 is available, worker is
  arm64-only and falls back on x86_64.
- Signing/notarization: keep the worker as an extracted data artifact under app
  support (not nested in the .app) to avoid re-signing hundreds of files; it
  runs as a child process, same trust model as today's bootloader-extracted
  Python. Verify on a clean, quarantined machine during release review.
- Worker must never be fetched at runtime; only bundled/provisioned input.
- If the worker misbehaves, fallback to CLI must remain fully functional.

## Progress log
- (started) checklist written; beginning P0.
- P0 done: 88 stale trees / ~5.2 GB removed; live download tree preserved.
- P1 done: per-child isolated TMPDIR everywhere; verified yt-dlp honors it;
  cleanup on exit/timeout/cancel; startup sweep. Committed.
