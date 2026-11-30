# Bridge, Envelopes, and Transfer Contract

Document role: canonical owner for the typed frontend↔backend contract,
envelope shapes, event delivery, and the versioned library-export format.
Nothing here redefines module internals; it defines the wire everything
crosses.

## Export refs

Track ids are engine identities and may contain characters the v1 ref pattern
rejects (accented or non-Latin metadata). `transfer::codec::transfer_ref`
therefore canonicalises each ref at export time: conforming ids pass through
verbatim, anything else becomes a deterministic opaque `ref.<hash>` value.
Playlist refs and `unassigned_track_refs` use the same mapping, so a manifest
stays self-consistent. Import resolution uses provider/source metadata, not
refs, so nothing depends on ref equality with engine ids. `domain::normalization::sync_key`
also NFKC-folds compatibility forms (fullwidth → ASCII) before deriving ids.

## What this owns

- Command/event envelope shapes, versioning, and validation rules.
- The `backend-event` delivery path and its threading guarantees.
- The TypeScript↔Rust contract duality: what must stay in sync.
- The `luno.library.export` v1 transfer format and its guarantees.
- Cross-boundary change paths (ordered traces for multi-layer work).

What it does not own: library/playback/download semantics (their module
docs), release packaging (`docs/release/desktop.md`).

## Entry points

- `src/shared/contracts.ts` — TS envelope types, guards
  (`isCommandEnvelope`, `isEventEnvelope`), `CONTRACT_VERSION`.
- `src/app/bridge.ts` — `createBridge` transport wrapper, `BACKEND_EVENT`
  (`"backend-event"`), `BACKEND_COMMAND` (`"backend_command"`), response
  validators per command family.
- `crates/luno-core/src/contracts/events.rs` — `Command`, `CommandEnvelope`,
  `Event`, `EventEnvelope`, `RepeatMode`, `RootStatus`, shutdown types.
- `crates/luno-core/src/contracts/types.rs` — shared shapes (`Track`, `TrackId`,
  `LibrarySnapshot`, `JobState`, `DownloadPhase`, `DiscoverSnapshot`,
  `PlaybackStatus`, …), `CONTRACT_VERSION`.
- `crates/luno-core/src/contracts/mod.rs` — module root.
- `crates/luno-core/src/state.rs` — `AppState::dispatch`, the single command
  entry point all Tauri commands funnel through.
- `src-tauri/src/main.rs` — Tauri command wiring (`backend_command`,
  `downloader_search`, `settings_load`, `transfer_preview`,
  `migration_status`, `track_artwork`, `missing_artwork_tracks`,
  `search_artwork_candidates`, `apply_artwork_candidate`, `track_duration`,
  discovery-key commands), `spawn_blocking` dispatch, pending-event drain,
  `luno-video://` scheme.
- `crates/luno-core/src/transfer/` — `codec.rs`, `planner.rs`,
  `provider_index.rs`: export/import of the v1 manifest.
- Playback uses `play_from_playlist` to carry explicit playlist origin,
  `import_legacy_play_counts` for the one-time browser-count migration, and
  `play_statistics_snapshot` to publish durable Home metrics.
- `contracts/library-export/v1/` — `schema.json`, `README.md`, `valid.json`,
  `invalid-unknown-field.json`.

## Invariants

- `CONTRACT_VERSION` is `1` on both sides (`contracts.ts`, `types.rs`).
  A version bump is a migration-grade change: both validators, both test
  suites, and this doc update together.
- Every command carries `{ version, request_id, command }`; `request_id`
  must be non-blank. Every event carries `{ version, event_id,
  generation, job_id, session_id, event }`; `event_id` is `event-<n>`,
  `n >= 1`.
- Unknown fields are rejected on both sides and in transfer manifests.
  `exact()` shape checks in TS mirror `deny_unknown_fields`-style
  strictness in Rust — an approved additive shape such as `phase` or
  `prepared` must be added to both validators together; arbitrary fields
  remain invalid.
- `delete_tracks` and `delete_playlist` accept an optional
  `final_copy_review_id`, preserving the original command shape for callers
  that omit it. Their validated `SafeDeleteResult` either reports deletion or
  returns the affected file labels and a single-use review ID without deleting.
  The confirmed command recomputes the last-copy result before it can remove
  files.
- The optional `SettingsInput.youtube_cookies_browser` field is allowlisted
  on both sides. `"none"` explicitly clears the preference; omitted or null
  values preserve existing config under settings merge semantics.
- `preview_download_playlist` takes `{url,destination}` and returns a validated
  `PlaylistDownloadPreview` with `{url,title,total,downloaded,unavailable,skipped,items}`.
  Counts are nonnegative integers and must account for all unique entries exactly:
  `total = downloaded + unavailable + skipped + items.length`. `items` use the
  existing SearchResult shape; only Rust's shared sync policy decides missingness.
  Downloader name-search limits range from 1 through 250; playlist enumeration
  remains complete and independent of that cap.
- Download failure Error envelopes use their existing optional `job_id` to
  associate safe diagnostics with a song. The frontend projects those messages
  per job and clears an older failure on a newer retry generation; unrelated
  global errors retain their existing bounded log behavior. Playlist Sync errors
  also remain in that log so authentication/review prompts continue to work.
- Frontend never recreates backend policy: it renders snapshots and sends
  commands. Queue order, scan results, job state, and playback position
  are backend-owned; frontend projections (`src/state/`) are read models.
- Playlist sync review summary and resolution commands remain backend-owned;
  issue responses include candidate local tracks, while the frontend only
  presents choices and sends the selected local track ID or dismissal.
- `dispatch` must leave the UI thread: `main.rs` runs it under
  `spawn_blocking`, and panics are caught and sanitized (never leak
  `PoisonError` internals to the UI).
- Ordinary command dispatch remains serialized for library mutation ordering.
  Pause, Resume, SetVolume, and CancelJob use a separate shared lifecycle guard
  so provider lookups cannot delay transport or cancellation. Shutdown takes
  that guard exclusively before closing task admission and tearing down audio;
  accepted controls finish first and later controls return `shutting_down`.
- Events publish over `backend-event`; the sink owns a dedicated delivery pump
  (`AppState::start_event_delivery_pump`, started at app setup) and command
  handlers do **not** drain events before returning. Publication (ID allocation
  and ordering) only enqueues: it never calls the event sink, so webview IPC
  latency cannot block transport, a heartbeat, or any other publisher, and a
  command response never waits for event emission. A synchronous post-command
  drain used to make every Next/Pause response wait for each queued event
  (measured 200-600 ms per command in the real app) and is deliberately gone. Delivery is single-consumer
  and in event-ID order. When a consumer falls behind, the claimed batch keeps
  only the newest whole-state event per domain (playback, video, statistics,
  library, queue, one entry per job/save) and preserves every delta, error,
  and control envelope, so the UI jumps to the current state instead of
  replaying a stale sequence. A failed delivery keeps the undelivered suffix
  queued and adds exactly one pending `delivery-error` envelope (further
  failures coalesce); the pending backlog itself is bounded. Shutdown publishes
  a terminal shutdown envelope and stops delivery.
- `playback_snapshot.queue` is optional. The backend omits it while the
  physical order is unchanged since the last snapshot the client received;
  `current_index`, `audible_track_id`, position, status, and generation are
  always present. Clients retain the last queue they saw (the frontend
  projection normalizes it, and `queue_changed` remains valid for explicit
  queue replacements). Older snapshots that always carried a queue remain
  valid.
- Download jobs may publish an explicit `finalizing` phase after helper
  transfer reaches its handoff and before validation/promotion completes.
  Discover snapshots may include stable keys in `prepared` and `unavailable`;
  these fields are additive for clients that still read older snapshot shapes.
  `discover_select` selects or retries one recommendation inside the active
  Discover projection without transferring ownership to focused preview.
- Playback snapshots include `audible_track_id` when audio is playing or
  paused. It can differ from `queue[current_index]` while a focused preview is
  sounding over a physical queue, including after Discover is disabled.
  Older snapshots without the field remain accepted by the frontend.
- `play_statistics_snapshot` carries track and playlist counts plus the
  one-time import marker. `play_from_playlist` supplies a source that ordinary
  `play_with_context` clears. Rust records a play only after successful audio
  start and persists counts under the runtime home; React projects the result.
- Artwork maintenance uses direct blocking-worker Tauri commands outside the
  versioned envelope: scans accept only current library track IDs, candidate
  searches resolve title/artist from the backend snapshot, and apply accepts a
  short-lived candidate token bound to the same track. The v1 event and command
  envelope shapes remain unchanged.
- Transfer manifests are metadata-only: no local paths, secrets, audio
  bytes, queue state, favorites, or history. Imports are additive —
  consumers never delete existing library content. A track without
  provider identity requires `ambiguity_confirmation_required: true`.
  The fixture set is intentionally duplicated in Luno Mobile; neither
  repo clones the other at build or runtime.

## Core flows

```text
user action → view/component → bridge.send(command) → backend_command
→ spawn_blocking → AppState::dispatch → state mutation
→ pending events → backend-event → backend_projection → re-render
```

```text
transfer export → transfer/codec → v1 manifest JSON → consumer validates
against schema.json + semantic rules → additive apply → coalesced rescan
```

## Adding or changing a command/event

1. Add the variant in `contracts/events.rs` (+ `types.rs` if new shapes).
2. Mirror it in `src/shared/contracts.ts` with guard/validator coverage.
3. Expose it in `src/app/bridge.ts` with response validation.
4. Handle it in `AppState::dispatch`.
5. Cover producer + consumer: Rust test plus `src/test/bridge.test.ts`
   or the relevant view/smoke test.
6. Update this doc only if envelope rules, delivery guarantees, or the
   transfer format changed — not for routine additions.

## Tests

- `src/test/bridge.test.ts` — envelope guards, migration-status parsing.
- `crates/luno-core/src/gate2_tests.rs`, `gate3_tests.rs`, `gate4_tests.rs`,
  `gate5_tests.rs` — command Dispatch behavior per domain; gate4 covers
  transfer codec against `contracts/library-export/v1/` fixtures via
  `include_str!`.
- `src/test/gate{2,3,4,5}_smoke.test.ts` — frontend-side smoke coverage.

Note: root `tests/*.test.ts` assert-scripts and root `tests/**/*.rs`
are **not** wired into `vitest.config.ts` or Cargo; they are not
executed by the canonical gate. Do not cite them as proof.

## Related canonical docs

- `project_brain.md` — cross-system flows and ownership.
- Module docs — semantics behind each command family.
- `contracts/library-export/v1/README.md` — wire-shape guarantees.
