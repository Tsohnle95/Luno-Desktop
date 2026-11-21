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
- [x] P2.1 `scripts/bench-ytdlp.sh`: CLI and worker `--version` x3, optional
  worker search, shared `_MEI*` leak count.
- [x] P2.2 Baseline: CLI 3.85-4.19 s per launch; worker 0.196-0.210 s warm
  (first run after provision 0.43 s); shared `_MEI*` after worker runs: 0.
  Real client round trip: worker start 121 ms, search 0.99 s, 360p download
  1.87 s (9.16 MB, 2 plan + 6 progress events).
- [x] P2.3 Budget recorded in `docs/release/desktop.md` (warm < 500 ms, job
  overhead < 300 ms excluding network); bench script is the release check.

### P3. Worker artifact (build + pin)
- [x] P3.1 `tools/ytdlp-worker/worker.py`: search (`ytsearchN:`), download with
  ladder + ffmpeg location, per-stream plan, byte progress, cancel, shutdown;
  stdout protocol-only (Python stdout redirected to stderr).
- [x] P3.2 `requirements.txt` (yt-dlp 2026.08.19, PyInstaller 6.22.3) and
  `build_worker.sh` (venv, offline tests, onedir, ditto zip, version + sha256).
  Output: `release-input/bin/luno-ytdlp-worker.zip`, 20,801,009 bytes,
  sha256 `312b7460ff942d815331ac377ca7b46f78f6b4811061ac55ac24c5c41cef7a8d`.
- [x] P3.3 Offline tests (5) with mocked YoutubeDL: search mapping, plan/
  progress/done, error + partial cleanup, cancel, real-process version/ping.
- [x] P3.4 Artifact verified: arm64 onedir 40 MB; cold 0.43 s, warm 0.11-0.12 s;
  real search 1.0 s; real 360p download 2.47 s with merge via ffmpeg.
- [x] P3.5 Worker spawned with an isolated TMPDIR via `isolate_child_temp`.

### P4. Rust worker client
- [x] P4.1 `process/ytdlp_worker.rs`: discovery, spawn with isolated temp,
  ready handshake/version, ids, reader/stderr threads, per-op timeouts,
  cancellation, crash detection, lazy restart via `current()`.
- [x] P4.2 API: `search(...)`, `download(..., on_update)`, `shutdown()`;
  blocking jobs run off the UI thread in existing video workers.
- [x] P4.3 Global handle configured in `main.rs`; lazily started; shut down in
  `shutdown_events_locked`.
- [x] P4.4 Discovery lives in `YtdlpWorker::discover` (directory entry, must be
  executable); never PATH.

### P5. Integrate with the video pipeline (with fallback)
- [x] P5.1 `yt_search_cancellable` uses the worker first, falls back to the CLI
  on worker absence/error.
- [x] P5.2 `download_ladder` uses the worker first with plan/progress mapping
  into `VideoProgress`; a worker error surfaces as a failed candidate (no
  double download); CLI only when no worker.
- [x] P5.3 Other `helper` consumers unchanged.
- [x] P5.4 One startup log line; worker stderr forwarded with a prefix.

### P6. Tests
- [x] P6.1 Client tests with an in-process transport: search mapping, plan +
  progress forwarding, cancellation request, dead worker, timeout + cancel,
  discovery; manual `provisioned_worker_round_trip` (ignored).
- [x] P6.2 Existing video tests pass with the worker unconfigured (CLI path).
- [x] P6.3 Containment tests cover helper kills; worker runs under the same
  isolated temp and produced no shared `_MEI*` entries.
- [x] P6.4 Full Rust gate: 298 passed, 8 ignored.

### P7. Release/provisioning/docs
- [x] P7.1 Manifest worker entry (onedir-zip, 2026.08.19, sha256, entry,
  architectures ["aarch64"], build recipe).
- [x] P7.2 Provisioning verifies archive hash, extracts, checks entry version
  and architecture; fail-closed.
- [x] P7.3 Bundle verification requires the pinned worker entry, version, and
  reviewed architecture.
- [x] P7.4 Docs updated: release (artifact/build/budget/signing/licensing/
  fallback), playback (worker lifecycle + tests), downloads-discovery
  (resolution + helper unchanged), third-party notices (NEW section).
- [x] P7.5 arm64-only documented with CLI fallback; universal2 needs a
  universal Python and a repeat review.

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
