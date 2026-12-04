# Playback, Video, and Media Keys

Document role: canonical owner for the authoritative playback queue,
playback clock, audio backend, failure recovery, video staging pipeline,
and OS media-key integration. It owns everything about what is playing
and what plays next.

## What this owns

- Queue policy: order, shuffle, repeat, next/previous, mutations.
- Successful library playback-start counts, queue playlist origin, and durable
  listening-statistics publication.
- Playback clock, seek, volume seeding, crossfade, sleep timer.
- Audio backend lifecycle (macOS cpal/Symphonia 0.6) and failure recovery.
- Video mode, staging pipeline, prefetch, and the `luno-video://` stream.
- Hardware media keys and Now Playing integration.

What it does not own: library snapshots and track identity
(`docs/modules/library.md`); download/discovery jobs
(`docs/modules/downloads-discovery.md`).

## Entry points

- `crates/luno-core/src/playback/queue.rs` — `QueueState`: authoritative order,
  shuffle, repeat, index.
- `crates/luno-core/src/playback/statistics.rs` — listening counts persisted under
  the stable runtime home with atomic replacement.
- `crates/luno-core/src/playback/clock.rs` — `PlaybackClock`.
- `crates/luno-core/src/playback/backend.rs` — `AudioBackend` trait (+
  `FakeBackend` under test); `backend_adapter.rs` (`CpalSymphoniaBackend`,
  macOS production path).
- `crates/luno-core/src/playback/recovery.rs` — `FailureRecovery`, auto-skip on
  undecodable fixtures.
- `crates/luno-core/src/playback/crossfade.rs`, `sleep_timer.rs`.
- `crates/luno-core/src/video/` — `staging.rs` (`VideoStage`, index cache),
  `runtime.rs`, `player.rs`, `source.rs`, `stream.rs`
  (`STREAM_SCHEME`, ≤2 MB ranged responses), `player.rs`.
- `crates/luno-core/src/state.rs` — `set_playing`, `video_stage_track`,
  `kick_video_pipeline`, `prefetch_plan`, ownership guards
  (`completion_may_publish`), pressure gate
  (`VIDEO_STAGE_PRESSURE_LIMIT`, `VIDEO_PREFETCH_DEPTH`).
- `crates/luno-core/src/media_keys.rs`, `crates/luno-core/src/platform/media_session.rs`
  — MPRemoteCommandCenter claim, Settings ▸ Playback honors.
- `src/components/VideoStage.tsx`, `src/components/PlayerBar.tsx`,
  `src/components/Queue.tsx` — frontend consumers.

## State ownership

- `AppState` owns the playback queue, current index/track, playback
  status, volume, video mode, video slots (`video_current`), staging
  inflight markers, and prefetch plan. The frontend reflects; it never
  reorders.

## Invariants

- Skips walk the existing shuffled order — `Next`/`Previous` never
  rebuild or re-shuffle. Toggling shuffle off restores true playlist order.
- Library context selection owns the unshuffled source order. Temporary
  preview/Discover queue projections preserve it; recommendation prefetch
  never owns playback and cannot restore its captured queue on skip or cancel.
  Switching shuffle off during Discover updates the physical order while
  preserving the audible recommendation and active projection.
- Library rescans keep IDs for surviving paths stable across duplicate-set
  changes, so the physical queue, its Discover capture, and the current-track
  projection continue resolving to the same files.
- Focused recommendation playback captures the physical queue. With Discover
  off, Previous/Next and natural completion restore that queue and move through
  its physical order even while a recommendation is audible. Prepared
  recommendation audio remains available.
- Discover owns a temporary recommendation projection while enabled. The
  projection shows the complete recommendation plan in order while preparation
  stays limited to the five-item rolling window. Pending rows are valid
  transport targets, and Previous/Next plus natural completion walk the
  recommendation order. Turning shuffle off during Discover keeps the mode
  active and resynchronizes the same projected queue. Toggling Discover changes
  queue policy only: it keeps the backend stream, playback clock, and audible
  item running. Disabling restores the exact captured physical queue and index
  while the recommendation continues; later Previous/Next and natural
  completion follow the physical queue. When traversal reaches a physical row
  after the projected recommendation block, Discover ends and restores the
  physical queue at that row's actual index before the new track is published
  as audible.
- The backend `PlaybackSnapshot.current_index` is authoritative; the frontend
  never re-derives it from `track_started` (duplicate ids made first-occurrence
  `indexOf` regress the queue panel). `audible_track_id` is separately
  authoritative for the sounding item when it is outside the physical queue.
- Queue-only snapshot publications (shuffle, repeat, and queue edits) preserve
  the active audio backend's position and duration; they do not restart the
  displayed playback clock at zero.
- Each async audio start and heartbeat carries a playback-owner generation.
  Selecting a queue item claims the new owner before replacing the queue;
  stale load failures, EOF callbacks, and stall recovery cannot advance or
  publish against that replacement. File decoding stays outside the short
  ownership lock, and only the matching owner may start and publish audio.
- Focused and Discover recommendation IDs are temporary keys derived from the
  trimmed artist/title pair. Frontend key sanitization follows Rust's Unicode
  code-point `safe_key`, so queue IDs resolve to the matching recommendation
  metadata in every playback surface.
- An explicit library queue edit while Discover is active ends the temporary
  projection before applying the edit to the physical queue. Projected
  recommendation rows cannot be removed or reordered as physical tracks.
  Focused preview updates its captured physical queue after a library edit so
  later handoff keeps that edit. Late Discover completions cannot reapply a
  disabled projection over the edited queue.
- Removing the currently-playing queue row restarts (or stops) output so audio
  matches the newly-current track instead of leaving the removed song playing.
  That replacement retires any focused preview session so a late completion
  cannot restart the old recommendation.
- Single-instance guard: a localhost port claim (`LUNO_INSTANCE_PORT`
  override for QA) prevents two instances last-writer-winning shared
  config.
- Staging requests collapse: repeated requests for one track dedupe to a
  single cancellable waiter; a finishing worker publishes only into an
  empty slot, its own placeholder, or a slot nothing newer claimed.
- The video ID and quality-tier mapping lives in the music-root
  `.luno_video_index.json` sidecar, so it survives app rebuilds and follows a
  copied library. Downloaded MP4s remain session cache files and can be
  reacquired from the saved mapping.
- A `Loading` video state always has a live inflight worker. Registry pressure
  defers before publishing, and cancellation/store-wait exits settle their
  owned slot, so playback-load/heartbeat stay available without orphaned
  spinners.
- Video source lookup uses the fast public results path first, falls back to
  sequential yt-dlp queries, and stops after three strict candidates.
  Artist/title relevance normalizes both library metadata and provider results
  before tokenizing, so macOS decomposed accents match the equivalent composed
  provider spelling without relaxing the relevance thresholds.
- Prefetch plans the audible item plus exactly five authoritative successors:
  physical successors for focused preview, projected successors for Discover.
- Current and successor downloads use a viewable H.264 quick tier: a
  progressive MP4 up to 480p when available, otherwise smaller 360p split
  streams before the 480p fallback. The current file publishes immediately,
  then a prioritized cancellable H.264 replacement up to 1080p swaps in place
  and republishes the video revision before speculative successor work resumes.
- Initial recommendation preparation owns quick-video assets for the same five
  temporary items as its audio window. Video and audio failures remain
  independent, and selecting an item adopts its prefetched video instead of
  downloading it again.
- Interactive video work outranks speculative work on the single yt-dlp
  worker: a manual stage request cancels any in-flight successor prefetch (and
  the previous track's upgrade) before queueing its download, and successors
  are re-kicked only after the current video publishes. The order is therefore
  current quick → current HD → successors; a future song never delays the
  video being watched. Uploads longer than 15 minutes skip the HD replacement
  and stay on the quick tier — a 51-minute 1080p upgrade is ~1.7 GB and would
  starve the interactive fetch.
- The staged-video store is a bounded session cache, not a library: startup
  wipes it (`VideoStage::at` → `cleanup`), and every Current-slot adoption runs
  `evict_after_current`, which keeps the adopted MP4, the predecessor it
  replaced, and the newest successor prefetches within five files / 2 GiB.
  Earlier `current-*` files, expired `next-*` prefetches, and download partials
  are unlinked, so a long-lived session settles around the playing video plus
  its prefetch window instead of keeping one full video per played track.
- App fullscreen is owned by an explicit shell state that collapses all grid
  chrome and lets the fixed video stage cover the complete viewport; Escape
  exits and controls appear through the existing hover layer.
- `null` progress covers source lookup, extractor setup, and transfers whose
  byte total is still unknown. Numeric progress is computed from yt-dlp's
  downloaded bytes over the selected video-plus-audio format plan; it stays
  monotonic, remains below 100 while the child/merge is active, and reaches
  100 only after the quick playable artifact is adopted.
- Playback snapshots carry the queue only while it differs from the last
  publication the client received (`QueueState::revision`). Position-only
  heartbeats, pause/resume/seek, and next/previous publish O(1) snapshots; the
  frontend keeps the last authoritative queue. A 3000-track context dropped
  from ~42 KiB per event to a few hundred bytes, and transport dispatch from
  ~4.5 ms to ~0.4 ms.
- Transport commands only enqueue events; the sink's delivery pump owns the
  webview and event delivery never runs under the publication lock. A slow or
  backlogged webview therefore cannot delay Pause, Resume, Next, or Previous,
  and a playing track's 400 ms heartbeat cannot block a click while it
  publishes.
- Pause and Resume are explicit idempotent commands. Transport commits share
  the playback-owner boundary with heartbeat recovery and audio starts, so a
  stale watchdog cannot restart output after Pause. Audio-device locking ends
  before video and OS snapshot publication; repeated pending Pause clicks cannot
  turn playback back on.
- Pause never gates staging: videos stage and publish `Ready` while
  paused; resume runs a catch-up pipeline pass when current video is
  unresolved. Dead `Loading` slots (no live worker) restage.
- Song-page video staging starts when the artwork's mode switch is enabled or
  while video mode is already enabled. Mode records user intent independently
  of helper availability or task admission; the song page retries a rejected
  stage request after capacity returns and reports terminal helper failures in
  its hover controls. Repeated requests coalesce with that track's live worker.
  Recommendation video preparation remains owned by the preview pipeline and
  is adopted independently of song-page video mode.
- Transport and queue commands (Play variants, Next/Previous, queue edits,
  shuffle/repeat, seek, pause/resume, volume) and the read-only provider
  `Discover` call take the **lifecycle read guard**, never the serial admission
  mutex. A ListenBrainz recommendation lookup holds a network call for a few seconds; when
  transport queued behind that serial admission, every Next in All Music waited
  ~1 s for the recommendation request to finish. Discover is serialized by its
  own service lock instead.
- Selecting another track from the **same context** is a position move, not a
  queue change: the current (possibly shuffled) order and `QueueState::revision`
  are preserved, so acknowledgements/events stay O(1). Rebuilding and bumping
  the revision here re-shipped all 4 298 ids (~250 KB) on every row click and
  made random song selections take up to 3 s. A genuinely different context
  (new scope or order) still rebuilds and bumps the revision.
- Video work (ordinary staging and speculative preview assets) runs only while
  the song page is visible **and** video mode is on. Enabling video mode while
  browsing does not start downloads; leaving the page cancels both the prefetch
  loop and the download in flight. Preview **audio** preparation is unchanged,
  but its request is debounced for two seconds and only runs on the Discover
  route (where recommendation previews are visible). Preparing them while
  browsing All Music launched yt-dlp/ffmpeg on every track; a click landing
  during that work was measured at ~2 s.
- Whole-history play-statistics snapshots are not published during a skip
  burst: the durable save still runs, and the UI receives counts once the
  selection has been quiet for three seconds (or on a forced/ shutdown flush).
- Video search and download use the optional persistent `luno-ytdlp-worker`
  when the release provisions it: one long-lived yt-dlp process per session
  (~0.1-1 s per job) instead of a one-file launch per operation (~4.5 s each).
  If the artifact is absent, fails to start, or dies, the same calls fall back
  to the pinned CLI; no behavior depends on the worker existing. The worker is
  stopped during shutdown and is never fetched at runtime.
- Auto-staging and the five-successor prefetch run only while the video
  surface is on screen: the Shell sends `set_video_surface` with the song
  page's visibility, and every other route reports it hidden. Leaving the page
  cancels a running pass immediately. This is load-bearing: the bundled
  `yt-dlp` is a PyInstaller one-file binary that takes ~4.5 s to start on a
  current Mac (it unpacks ~35 MB per launch), so staging videos while the user
  browses and skips through the library spawned multi-second helper processes
  on every track change and made playback feel like it needed a restart.
  Browsing now launches zero helpers; opening the song page stages the audible
  item (and its successors once settled).
- Auto-staging on track start is also debounced: each new start cancels the
  running pass immediately and schedules one kick once the selection has been
  stable for `VIDEO_AUTO_STAGE_SETTLE` (700 ms), superseding any pending kick.
  The pass resolves its six metadata lookups in one library pass instead of
  cloning the whole snapshot per start, and prefetch submission respects
  `VIDEO_STAGE_PRESSURE_LIMIT` so it can never crowd out transport work.
- Slow-start audio diagnostics: the decoder logs (and only logs) when opening
  a container takes over 100 ms or the first samples take over 250 ms, so a
  storage/decoder regression is visible in the app's stderr without noisy
  per-track output.
- During a track transition, video staging follows the active selection owner:
  Discover's projected current row, then a focused preview, then the selected
  library queue row, with the last confirmed audible ID as fallback. The
  playback pipeline updates audible identity before kicking video staging, so
  a previous track cannot start a competing lookup for the new selection.
- Master volume is shared atomically with the macOS output callback. Mute
  applies during a slow producer shutdown or track load, without waiting for
  the backend mutex, and survives each output-state replacement.
- A healthy macOS output stream survives track changes, stop, and pause/resume.
  Its callback follows a replaceable track-state slot; retired decoders retain
  only their old buffers. Decoder cancellation never joins blocked file reads
  on the transport path: finished workers are reaped without waiting, and
  shutdown joins the remaining workers. At most eight retired producers may
  remain blocked before new loads report an I/O error. Device errors flag the
  shared output stream for rebuilding on the next play, independently of the
  selected track.
- The macOS decoder supports WebM audio with Vorbis or mono/stereo
  Opus alongside the existing M4A/AAC, MP3, FLAC, and WAV formats. It selects
  a registered audio codec from the container's tracks, skips video tracks,
  and keeps streaming output normalized to 44.1 kHz. Opus decoder state is
  reset after seeks; start-of-stream pre-skip is not applied again.
- Symphonia metadata readers (ID3v1, ID3v2, APE) are explicitly enabled
  alongside audio formats. In particular, large embedded MP3 covers must be
  consumed as ID3 metadata before probing the audio, rather than searched as
  junk within the probe's bounded search window.
- Video responses are small ranged windows (stock asset protocol buffered
  whole files and froze the window on 100 MB+ MP4s).
- Media keys control Luno via MPRemoteCommandCenter instead of falling
  through to Apple Music; test-harness volume is zeroed to keep `cargo
  test` silent on the production audio path.
- Platform media keys are an explicit seam
  (`apps/luno-native/src/media_keys.rs`): macOS installs the engine handler and
  reports "Media keys: active". Windows (SMTC message-only window) and Linux
  (MPRIS over the session bus, `mpris`/`zbus`) are not implemented yet, so the
  shell reports "unavailable" instead of silently dropping transport keys.
  Every platform must map transport events to `AppState::handle_media_key`,
  which owns the status-aware policy; platform code must not reimplement it.
- `AppState::publish_playback` publishes truthful Now Playing metadata
  (title/artist/album/duration/elapsed) plus
  `MPNowPlayingInfoCenter.playbackState` (Playing/Paused) on every snapshot.
  A launch-only claim without `playbackState` loses key routing on current
  macOS; disabling Settings ▸ Playback releases the claim (Stopped + cleared
  info).
- Queue selections publish their cursor while audio loads, but enter recent
  history only after the backend starts output. Streaming EOF advances as soon
  as the decoded output buffer drains; the multi-second stall watchdog remains
  a recovery path for a dead stream, not normal track completion.
- Track counts increment at that successful audio-start edge: repeated starts
  count separately, while pause/resume and failed loads do not. A queue started
  with `play_from_playlist` retains that source through next and repeat; a
  playlist count increments only if the started local track is still a member.
  A start only marks counts dirty in memory. Durable writes are coalesced on
  the delivery pump (at most one write per second, plus pause/stop/queue-clear
  requests and a synchronous shutdown flush): the whole-file JSON write costs
  26–62 ms of fsyncs and, when performed per start, made rapid skipping fight
  over the writer lock and lag by seconds. The whole-history
  `play_statistics_snapshot` publication rides the same coalesced flush.
  Counts are atomically saved in `.luno_play_statistics.json` under the runtime
  home and survive app rebuilds. Historical playlist-origin counts are not
  inferred from per-track totals.

## Core flows

```text
play_with_context → claim playback owner → healed queue → backend load
→ owner-checked start → clock → owner-checked heartbeat
→ auto-advance / repeat / failure-recovery skip
next/previous → index walk (no rebuild) → backend load → video pipeline kick
kick_video_pipeline → prefetch plan → dedupe/inflight → stage → Ready event
→ luno-video:// ranged stream → <video>
media key → MediaKeys → handle_media_key → playback command → dispatch
```

## Tests

- `crates/luno-core/src/gate3_tests.rs` — playback/queue semantics.
- `state.rs` unit tests — toggling shuffle on and off preserves the active
  playback position in each published snapshot.
- `playback/backend_adapter.rs` — blocked-decoder replacement/pause, stream
  retention, isolated samples, and volume continuity. Explicit live-device
  timing check: `cargo test --manifest-path crates/luno-core/Cargo.toml
  native_output_transport_latency -- --ignored --nocapture` (muted output).
- `state.rs` unit tests — shuffle walk-back, staging pileup/pressure,
  pause-staging, corpse restage, resume kick, prefetch plan, stale-context
  healing.
- `state.rs` `transport_regression_tests` — the 2026-11-20 spam regressions:
  Pause/Next never wait for an in-flight sink delivery, an unchanged queue is
  not re-published on transport/heartbeat snapshots, reattaching the webview
  replays the queue, a slow consumer receives only the newest state, rapid
  starts do not write listening counts per skip, a skip burst launches no
  video lookups (while the settled track still stages), and rapid skips during
  a slow load do not queue abandoned storage reads.
- `state.rs` unit tests — publication never waits for delivery, coalesced
  delivery errors, and the bounded pending backlog.
- End-to-end transport harness (dev build):
  `LUNO_TRANSPORT_PROBE=1 VITE_LUNO_TRANSPORT_PROBE=1 LUNO_INSTANCE_PORT=48714 npm run tauri dev`.
  It opens All Music, enables shuffle, then **clicks 15 real rows and the real
  Next button**, measuring click→invoke response, →track_started, →player-title
  update and →position; it writes `$TMPDIR/luno_transport_probe.json`.
  Acceptance after the scan settles: random rows under 150 ms invoke / 180 ms
  start; Next under 100 ms invoke / 100 ms title. A pre-fix run showed Next at
  0.9-2.6 s while the invoke itself was queued on the serial admission.
- `process/ytdlp_worker.rs` tests — client protocol mapping (search, plan,
  progress, cancellation, timeout, dead-worker failure, discovery) against an
  in-process transport. Manual round trip against the provisioned artifact:
  `cargo test --lib provisioned_worker_round_trip -- --ignored --nocapture`
  (needs the worker zip provisioned and network access).
- `tools/ytdlp-worker/tests/test_worker.py` — offline worker protocol tests
  (mocked yt-dlp): search mapping, plan/progress/done, cancel, error, and a
  real-process `--version`/ping handshake. `scripts/bench-ytdlp.sh` reports
  one-file vs worker startup and shared-temp leaks.
- `src/test/gate3_smoke.test.ts`, `src/test/views/video_stage.test.tsx`.

## Related canonical docs

- `docs/modules/library.md` — track IDs the queue references.
- `docs/modules/frontend.md` — PlayerBar/Queue/VideoStage rendering.
- `docs/modules/contracts.md` — playback/video command envelopes.

### Windows SMTC implementation plan

Not implemented yet; the seam (`apps/luno-native/src/media_keys.rs`) reports
"SMTC integration is not implemented yet" and the transport policy is already
platform-neutral (`AppState::handle_media_command`). The implementation is
mechanical once a Windows machine is available to verify it:

1. **Session.** Activate `Windows.Media.SystemMediaTransportControls` through
   `ISystemMediaTransportControlsInterop::GetForWindow(hwnd, IID_PPV_ARGS(&smtc))`
   (`windows` crate features: `Media_SystemMediaTransportControls`,
   `Media_Core`, `Storage_Streams`, `Win32_Foundation`,
   `Win32_UI_WindowsAndMessaging`). The HWND is a message-only window
   (`CreateWindowExW(..., HWND_MESSAGE, ...)`) on a dedicated thread with a
   `GetMessageW` loop; SMTC callbacks arrive on that thread, so forward them to
   the engine as `MediaCommand`s (same mapping the MPRIS handler uses) instead
   of touching UI state.
2. **Capabilities.** Enable Play/Pause/Next/Previous; disable what the engine
   cannot honour (seek/shuffle) with `IsEnabled(false)` so the OS greys them.
3. **Events.** Register `ButtonPressed` (and optionally
   `PlaybackPositionChangeRequested`); store every `EventRegistrationToken` and
   revoke it on shutdown before disabling the session.
4. **Metadata and timeline.** Publish `DisplayUpdater.MusicProperties`
   (Title/Artist/Album) + `Update()`, and `TimelineProperties` (Start 0,
   EndTime = duration, Position) on the same republish throttle as macOS/MPRIS;
   `SetPlaybackStatus(Playing|Paused|Stopped)` comes from the snapshot. The
   thumbnail is optional (artwork bytes via `InMemoryRandomAccessStream`).
5. **Wiring.** `media_keys::publish(NowPlaying)` already exists and is a no-op
   off Linux; give it a Windows branch that posts the snapshot to the SMTC
   thread, mirroring the Linux publish hook.
6. **Verification.** Real keyboard media keys and the Windows media flyout;
   the automation surface is the `Windows.Media.Control` namespace (e.g. from
   PowerShell), which can list the session and send play/pause while the app
   runs.

