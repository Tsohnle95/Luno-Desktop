# Downloads, Discovery, Previews, and Managed Toolchain

Document role: canonical owner for the downloader, recommendations and
preview sessions, the bundled FFmpeg/yt-dlp toolchain, process
supervision, and the background task registry. It owns everything that
fetches from outside the local library.

## Download helper

The helper the engine invokes is a Rust binary
(`crates/luno-download-helper`) that mirrors the original POSIX shell
script's contract: it builds the reviewed yt-dlp argument vector, keeps the
download inside `<destination>/.luno-download-staging/<name>.<pid>/`, moves the
single produced file into place, and inherits stdout so the engine still parses
`LUNO_PROGRESS=` / `LUNO_BYTES=` lines. The script remains in
`src-tauri/resources/bin/` for legacy Tauri bundles; the native bundle ships
the binary. `crates/luno-download-helper/tests/contract.rs` pins the argument
vector, preview mode, staging cleanup, exit codes and the symlink refusal
against a stub yt-dlp.

## What this owns

- Download jobs: search, staging, validation, atomic promotion, retry,
  sync, CSV ingestion, URL queueing.
- Discovery (ListenBrainz Labs) and recommendation artwork.
- Preview sessions: tap/next/previous/cancel, temporary assets isolated
  from the library until explicit save.
- Managed binaries (FFmpeg/ffprobe/yt-dlp, plus the optional persistent
  `luno-ytdlp-worker` used by video staging) discovery and fail-closed
  behavior; process supervision.
- `TaskRegistry` capacity, cancellation, and shutdown behavior.

What it does not own: library snapshots and promotion targets
(`docs/modules/library.md`); release provisioning of the binaries
(`docs/release/desktop.md`).

## Entry points

- `crates/luno-core/src/download/` — `coordinator.rs` (`DownloadCoordinator`),
  `workflows.rs`, `promotion.rs` (`promote_output`, `CollisionPolicy`,
  audio-signature validation), `search.rs`, `sync.rs`, `csv.rs`,
  `markers.rs`.
- `crates/luno-core/src/discovery/` — `service.rs` (`DiscoveryService`,
  validated recommendation metadata), `artwork.rs`.
- `crates/luno-core/src/preview/` — `session.rs` (`PreviewSession`),
  `discover_mode.rs`, `assets.rs` (`PreviewAssetStore`), `save.rs`
  (manual promotion primitive used by the gate-5 smoke harness; the
  recommendation save path does NOT promote previews).
- `crates/luno-core/src/process/` — `supervisor.rs` (`Supervisor`,
  `ProcessRegistry`), `executables.rs` (managed-binary discovery by kind).
- `crates/luno-core/src/runtime/` — `task_registry.rs` (`TaskRegistry`,
  `TaskSpec`, cancellation tokens), `preview_worker.rs`
  (`prepare_preview`), `shutdown.rs`, `gate5_smoke.rs`.
- `crates/luno-core/src/state.rs` — job registry, `start_download` containment,
  discovery-key state, preview/video toolchain holders.
- `src/views/DownloaderView.tsx`, `src/views/DiscoverView.tsx`,
  `src/components/DownloadTabs.tsx`, `src/components/Recommendations.tsx`.

## Downloader presentation

The downloader has Search, Sync, and Duplicates tabs. Search accepts YouTube
names, video URLs, playlist URLs, and uploaded Exportify CSV files. URL lookup
enumerates the actual source; playlist results become independent normal jobs.
Watch links carrying generated radio/mix IDs (`RD…`) or `start_radio=1` resolve
their explicit video, stripping radio parameters before yt-dlp. These playback
mixes are not treated as saved playlists. Explicit saved playlist links still
enumerate the full source.
CSV rows without downloadable URLs become YouTube metadata queries. Each
Download click appends captured metadata, source, and destination to the same
FIFO request queue and starts it automatically. The Downloader admits one normal
job at a time; later searches, playlist batches, and CSV imports append after
existing requests. A pending admission retains its slot until the backend
responds, and cancellation requested before acknowledgement is delivered once
the job is admitted. Elapsed time alone never marks a pending command failed.

The page renders song rows with inline progress, finalization, waiting position,
completion, cancellation, and actionable failure/retry states. Requested rows
remain visible across search/input changes; there is no selection prerequisite,
separate staging queue, or standalone progress/log panel. Cancel removes a waiting
request or cancels its active backend job. Retrying appends the captured request
through the same sequential queue. Repeated Download actions do not duplicate
active, waiting, or completed source/destination pairs.

Download event generations and delivery order are tracked per job ID. A newer
concurrent job must not suppress another job's progress, cancellation, completion,
or retry generation.

Normal download failures publish an Error envelope carrying the same job ID as
its terminal JobUpdated event. Typed promotion failures explain destination
collisions and output validation; provider diagnostics are classified into safe,
actionable messages using the complete stderr context. Raw helper diagnostics,
local paths, and signed URLs are never displayed as error text.

Duplicates lists repeated artist/title groups in the library. Kept duplicate
groups are a persistent review list, with JSON import/export and a Review again
action. Keeping a group hides that review item; it does not authorize replacing
files or weaken the runtime's collision protection.

Playlist URL preview uses `preview_download_playlist` with the selected physical
destination. It returns canonical URL, provider playlist title, complete unique
entry count, present/unavailable/skipped counts, and only missing download items.
The preview shares Sync's destination-scoped filename, review, and unresolved-source
policy without modifying sidecars. Playlist enumeration has no search result cap;
malformed or truncated provider output fails explicitly instead of showing a
partial playlist as complete. A watch URL with a `list` parameter enumerates that
playlist through its canonical playlist URL.

Name searches accept a cumulative limit up to 250. The first request can use the
fast public results page; requests above 25 use yt-dlp search with the requested
count and a 60-second lookup budget so initial-page results cannot cap pagination.

## State ownership

- `AppState` owns download jobs, the process registry, the task registry,
  the discovery client and its cache, preview sessions, and preview/video
  toolchain paths. Preview assets live in a temporary store outside the music
  library.

## Invariants

- Production downloads are M4A/AAC (`--audio-format m4a`; the reviewed
  FFmpeg has no MP3 encoder) — see
  `docs/decisions/download-format-m4a.md`. Promotion accepts MP4 `ftyp`
  plus ID3/MPEG signatures; destinations are `*.m4a` in production.
- Jobs publish truthful progress, validate staged media, promote
  atomically inside the configured library root, and trigger a coalesced
  rescan. The post-transfer validation/promotion interval is published as
  `finalizing` so the UI stays live while the file becomes playable. Missing
  parents outside the root are rejected, never created.
- Normal downloader jobs have a three-job coordinator limit and are tracked
  by job ID for independent cancellation and shutdown draining. Each helper
  receives a per-attempt home keyed by library root, job ID, and generation
  under an app-specific system temporary directory;
  the home is removed after the helper exits. Playlist sync stays sequential
  and mutually exclusive with normal downloader jobs.
- Download helper invocations receive the source (`scsearch1:`-style or
  URL); the bundled helper resolves via `resolve_bundle_helper`
  (resource dir → manifest dir). Retry reuses the stored job.
- The helper builds its yt-dlp argv without word-splitting so bundle paths
  containing spaces (e.g. `/Applications/Luno Desktop.app/…`) survive as a
  single `--ffmpeg-location` value; a split flag once starved yt-dlp of
  ffmpeg, failing every preview/download postprocess step (2026-09-09).
- Managed yt-dlp calls ignore user configuration so a local archive, simulate
  flag, or alternate output path cannot turn a successful lookup into a
  missing preview file. Node is enabled when already available on PATH; no
  runtime binary is added to the managed bundle. The video pipeline prefers
  the persistent `luno-ytdlp-worker` when provisioned and falls back to the
  one-file yt-dlp CLI otherwise; the downloader helper workflow is unchanged
  and still uses the one-file binary.
- A direct-media HTTP 403 gets one automatic retry through YouTube's HLS audio
  rendition, which avoids the selectively enforced GVS proof-of-origin token.
  Other failures remain terminal, and the normal provider-neutral quality
  selector remains the first attempt.
- Discovery metadata is validated before preview/download work. Preview
  assets stay temporary and hidden from the library: a preview is a
  disposal-oriented ADTS transcode with no cover art or tags, so an
  explicit save never promotes it — the save queues a durable download
  instead, and only that pipeline embeds the thumbnail/metadata and
  normalizes loudness. A save whose target file already exists reports
  `already_saved` without downloading again.
- Prepared recommendation files belong to the active recommendation seed,
  independently of whether focused preview or Discover currently presents
  them. Previous/Next, a mode handoff, and disabling Discover retain valid
  files; a different seed or app cleanup replaces the bounded cache.
- Focused Preview Next/Previous starts an already prepared successor, and a
  selected item starts when its cached file is adopted after a pending tap.
  A preserved focused completion cannot retake audio after Discover selects
  a different row. Preview audio and its clock heartbeat share one admitted
  worker and playback-owner generation; a stale preview load, completion, or
  session callback cannot reclaim audio after a library or Discover selection.
  Admission failure marks the selected row unavailable instead of leaving a
  silent, apparently active preview.
- Outside Discover mode, each audible library seed owns an automatic five-item
  preparation window. Enabling Discover preserves the active preview session
  and its preparation driver; disabling Discover restores the physical queue
  without restarting the audible item. A focused tap requests the selected
  item plus its next five successors.
- Preview preparation/playback failures surface only through the preview
  snapshot's per-row `unavailable` state; the retrying prefetch pipeline does
  not publish global error events (which stacked an undismissable banner).
  Discover uses the same per-row failure state and advances past a failed
  recommendation without publishing a session-wide error banner.
- Discover mode projects its rolling recommendation window into the queue
  immediately — pending items are prepared on selection — so Next/Previous walk
  the temporary list instead of falling through to the physical library. Its
  cursor anchors to the audible recommendation when a focused preview is
  already playing. It publishes ready asset keys and adopts files already
  published by the active preview driver. Queue handoff recognizes an earlier
  ordered projection from the same session when an asynchronous asset update
  races a selection, while unrelated or reordered queues still end the session.
  When playback reaches a physical library row after the recommendation block,
  the backend ends that session and restores the physical queue at the row that
  just started. If the user left Discover enabled, the frontend fetches
  recommendations for that physical track and starts a fresh session for it;
  turning Discover off cancels this continuation. A shuffle change that ends
  the backend session also starts a fresh session when Discover remains
  requested, including when the audible seed is still the same song.
- Each presentation mode has one serialized completion driver. The active
  PreviewSession owns preparation for its window while Discover is enabled;
  Discover adopts those completions and waits before launching work outside
  that window, so toggling does not cancel or duplicate an in-flight download.
  A terminal success or failure releases its in-flight key, failed rows leave
  the transport projection, and explicit selection retries them. The
  automatic five-item window skips a failed row and continues to its
  successors; it does not retry a failed row in a loop. Worker deadlines
  terminate the helper process tree and encoder; provider failures include a
  bounded diagnostic tail instead of an opaque helper error. An active
  preview session is published only after its completion driver is admitted.
  Per-item task-capacity pressure stays pending and is retried by that driver;
  a driver panic closes the session and marks its unprepared window rows
  unavailable. The cancellation watcher is joined on every worker exit. Plain
  metadata queries go directly to the managed helper as `ytsearch1:` sources.
  If its first YouTube result requires age verification, preview preparation
  tries a bounded set of alternate public search results; cancellation remains
  effective between candidates. A worker keeps only a cloned store handle
  during helper/encode work, so a new tap, Discover toggle, or save lookup does
  not wait on the helper. Store generation changes, cleanup, and publication
  share a short lock that prevents stale files from being published.
- Preview percentages are computed from yt-dlp's machine-readable downloaded
  and exact/estimated total bytes. Helper startup, source resolution, zero-byte
  samples, and unknown totals remain indeterminate; transfer values stay
  monotonic and below 100. Only atomic publication reports 100 and makes an
  item playable.
- Discovery uses ListenBrainz Labs (`acr-lookup` then `similar-recordings`)
  with no API key, account, or Luno server. The seed title drops
  source-upload labels such as “Official Music Video” but keeps version text
  such as “(Live)”; only a unique normalized recording match proceeds to the
  similarity lookup, and the seed/reference recording is never returned.
  A valid empty result (unmatched, ambiguous, or no neighbors) is success,
  not an outage. Successful results cache for seven days, empty results for
  30 minutes, and a positive result up to 30 days old survives a provider or
  rate-limit failure. Labs requests are paced at one per second and a
  429/503/`X-RateLimit-Remaining: 0` response enters the advertised cooldown.
  Results are filtered locally against the library and seed, then limited.
  Cover Art Archive artwork from the similarity row is preserved; missing
  covers resolve through the bounded Deezer artwork cache. Up to four scoped
  workers share a six-second lookup budget with two-second HTTP timeouts;
  successful covers and definitive misses are cached, while transient provider
  failures remain retryable. Rows and every playback projection use the same
  deterministic generated Luno artwork when no usable cover is resolved; the generated palette set excludes the retired neutral gray
  and white cross/star treatment. Hosted Labs access is unversioned and is not
  covered by an unlimited-use agreement; confirm expectations with MetaBrainz
  before a broad release.
- Serialized preview audio and bounded quick-video preparation start together
  for the same five recommendation items. They publish independently, while
  the audible track's quick and final-quality video retains admission priority
  over speculative recommendation video work.
- URL and URL-queue downloads resolve title/artist through a best-effort
  yt-dlp metadata probe (`validate_direct_url` → `probe_media`) and name the
  output `Artist - Title.m4a`, because the scanner derives metadata from the
  filename; without it those downloads surfaced as the opaque job id +
  "Unknown artist". A failed probe degrades the filename only, never the
  download. `src/state/download_naming.ts` owns the shared naming/display
  policy.
- `luno-download-helper` writes yt-dlp intermediates into
  `.luno-download-staging` beside the destination, then moves the completed
  file into place on the same filesystem. The scanner and sync matcher skip
  that directory and ignore legacy `.part.<format>` files, so a temporary WebM
  cannot appear as a song or suppress a later sync item.
- A physical playlist may link to several canonical YouTube playlist URLs. A
  sync enumerates each source in the saved order through the supervised yt-dlp
  boundary, combines the entries, and keeps the first occurrence of each video
  ID. It aborts before changing unresolved or review state if any source lookup
  fails. The source list lives in the versioned
  `.luno_playlist_sync_sources.json` sidecar; the legacy
  `.luno_playlist_urls.json` map mirrors the first URL for older builds. Sync
  skips audio already present in the selected physical playlist. Files elsewhere
  in the library do not satisfy that destination. Append-only `.downloaded_vids`
  markers record history; a marker cannot hide deleted physical audio. Old
  `.sync_failed_vids` markers do not block an explicit retry. Each new item
  downloads sequentially as M4A into the selected playlist folder; its success
  marker is persisted before the sync advances. Each item may take as long as
  its helper needs to finish; successful long-form audio is not failed by a
  fixed wall-clock cutoff. Sync and single downloads share one admission gate,
  publish normal `sync` job events, support process-group cancellation, and
  trigger a coalesced scan after new files arrive.
  Flat enumeration is not evidence of availability. A concrete unavailable
  extraction is recorded in the playlist-scoped atomic
  `.luno-sync-source-state.json` with the original ID, title, channel, duration,
  reason, and attempted source; that unresolved original is skipped on later
  syncs until the user explicitly selects/retries a source. If matching audio
  later appears through another download path, sync reconciles that local match
  using the same filename key, records the original ID as satisfied, and clears
  the stale unresolved source. Source mappings
  are keyed by the original playlist ID but provide only the helper URL. A
  selection authorizes one durable retry; a failed/unavailable retry is not
  repeated automatically, while a validated output records success against
  the original ID and clears its unresolved issue.
  Candidate search is bounded and only runs for an unresolved entry requested
  by the user. Search results are review suggestions, never automatic choices.
  Review also offers local tracks with the same normalized song title, even
  when artist or uploader names differ. The user must choose a match; Luno
  stores its root-relative path or an explicit dismissal in the separate,
  playlist-scoped `.luno-sync-review-state.json`. A live replacement or
  dismissal suppresses repeat attempts without recording a downloaded marker.
  If the replacement file disappears, the issue becomes reviewable again.
  Resolutions are pruned only after a successful playlist lookup confirms the
  source video ID has left that YouTube playlist. Settings → Sync Review lists
  outstanding issues for linked playlists (and old issues whose link was
  removed), and opens the same review dialog as the context menu.
  From Review, an explicitly chosen candidate also supports the normal
  single-download coordinator directly into that playlist folder, so the
  recovery path uses the same staging, validation, promotion, and rescan as a
  regular Downloader result. Successful local matching then reconciles the
  original playlist ID and issue state.
  Source mappings and pending selected-source retries survive restarts. A
  direct candidate-download failure leaves the source available for one
  explicit sync retry; sync consumes that retry authorization before starting
  the helper. Playlist lookup ignores yt-dlp user configuration and first
  attempts a lookup without browser cookies. If YouTube reports an
  account-access error, retry may use cookies after the user selects a
  signed-in browser in Settings or
  directly in the playlist sync prompt. The browser name is persisted, while
  yt-dlp reads the cookie store during playlist enumeration; Luno does not
  export or persist a cookie file, and per-song downloads continue through the
  existing helper path without browser cookies. Any account-only lookup failure
  offers the same in-place browser selection and retry after the anonymous
  lookup fails.
- Playlist titles come from physical library folder names and do not establish
  where their songs came from. A linked sync URL and its log can show playlist
  sync history; ordinary search and direct-URL downloads do not keep a
  per-file source-URL ledger, so their exact original source cannot be
  reconstructed from the playlist name.
  Each attempted video appends a dated title, outcome, and failure reason to
  `.luno-sync-log.jsonl` in that playlist folder. This is display history,
  not a dedupe marker; `.downloaded_vids` remains the success source. The
  playlist Log shows successful additions, while the separate sync error view
  shows per-song reasons from the latest failed run, including unavailable
  source attempts. A failed job reports the first per-song error and links to
  that error view.
- Missing or mismatched managed tools fail closed with degraded media
  behavior surfaced — never silent success, never an unreviewed download
  at build time.
- Blocking network/process work runs off the UI thread through the task
  registry (bounded slots) or `spawn_blocking`; capacity and thread-creation
  failures are returned to the caller instead of panicking through task
  admission; cancellation and shutdown drain are first-class.

## Core flows

```text
search_downloader → results → start_download → helper spawn → staged output
→ signature validation → atomic promote → coalesced rescan → job succeeded
playlist sync → supervised flat enumeration → library/marker dedupe
→ sequential helper downloads → per-item success marker → coalesced rescan
discover → validated recommendations → shared temporary assets → focused tap
or Discover projection → select/next/previous → explicit save →
durable download (artwork + tags + loudness embedded by the helper)
→ chosen playlist → library
```

## Tests

- `crates/luno-core/src/gate4_tests.rs` — downloader, promotion, transfer codec,
  settings/transfer; `gate4_real_dl_test.rs` — real-download path.
- `crates/luno-core/src/gate5_tests.rs`, `runtime/gate5_smoke.rs` — discovery,
  preview, video readiness smoke.
- `src/test/gate4_smoke.test.ts`, `src/test/gate5_smoke.test.ts`,
  `src/test/views/downloader.test.tsx`.

## Related canonical docs

- `docs/decisions/listenbrainz-discovery.md` — keyless discovery provider.
- `docs/decisions/download-format-m4a.md` — why production output is M4A.
- `docs/release/desktop.md` — pinning, provisioning, bundle verification.
- `docs/modules/library.md` — scan/rescan and promotion targets.
- `docs/modules/contracts.md` — job/download command envelopes.
