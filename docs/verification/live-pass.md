# macOS live pass (native shell)

Document role: the owner-run validation the automated gates cannot cover —
real audio/video output, interaction, media keys, and the release-build memory
budgets. Run it on the Mac that will ship. Record results in the table at the
bottom; attach screenshots where something looks wrong.

## Build and launch

```bash
# Release build + development bundle (pinned media binaries must be provisioned
# into src-tauri/resources/bin first; see docs/release/desktop.md).
./scripts/package-native-app.sh

# Launch the bundle (preferred: behaves like the shipped app)
open "dist-native/Luno Native.app"

# …or run straight from the checkout
cargo run --manifest-path apps/luno-native/Cargo.toml
```

The startup log should print `engine ready`, `window built`, and
`window shown … (visible: true)`. If the window does not appear, `Cmd-Tab` first;
report the three lines if it is still missing.

## Functional checklist

Tick each line; note anything unexpected with the screen and what you did.

**Library**
- [ ] All Music shows the expected track count and rows render artwork/title/artist/album.
- [ ] Scrolling is smooth; no blank rows or flicker.
- [ ] Search filters as you type; clearing restores the list.
- [ ] The sort button cycles all orders; "recently added" and duration sorts look right.
- [ ] Favorites scope shows your favorites; the heart toggle updates the row and survives relaunch.
- [ ] Clicking an artist name opens the artist collection; clicking the album opens the album collection; Back returns.
- [ ] Song page: artwork, title/artist/album, Play/Favorite/Edit/Delete/links all behave.
- [ ] Home and Recent show sensible content; Recent Clear works.

**Playback**
- [ ] Play/pause, next/previous work, including at the start/end of the queue.
- [ ] Dragging the progress bar seeks cleanly (audio and the time labels agree).
- [ ] Volume slider changes loudness; the value survives relaunch.
- [ ] Queue panel highlights the current row; reorder arrows move rows and playback follows.
- [ ] Hardware media keys and Control Center show the current track and control it.
- [ ] Pausing and resuming does not glitch or double-start the track.

**Discovery**
- [ ] Discover loads recommendations for the playing track (Last.fm key present).
- [ ] Play on a recommendation starts a preview; Prev/Next/Stop behave.
- [ ] Start Discover turns on Discover mode; Play selects a recommendation; Next advances through recommendations, not the library.
- [ ] Save on a recommendation queues a download into the chosen playlist and the file appears in the library.

**Video**
- [ ] The Video toggle stages the current track's video (progress appears for large files).
- [ ] Frames render in the pane; audio remains the song's audio (video is silent).
- [ ] Fullscreen shows the video; Exit returns to the app.
- [ ] Seeking and pausing keep the picture close to the audio (restart-on-drift is expected, not a jump cut).
- [ ] Switching tracks swaps the video; leaving video mode stops decoding.

**Downloads**
- [ ] Search finds results; Download into a playlist produces a playable M4A with artwork.
- [ ] Pasting URLs (one per line) queues jobs and they run one at a time.
- [ ] Importing a CSV queues rows; invalid rows/URLs are reported, not silently dropped.
- [ ] Cancel stops a running job; Retry re-runs a failed one; job labels/detail are readable.
- [ ] Playlist sync: setting a URL, syncing, sync log, and the review (candidates / use local copy) all behave.

**Artwork**
- [ ] Scan finds tracks without embedded art.
- [ ] Find art returns candidates; Apply embeds the chosen cover (verify in Finder/Get Info).
- [ ] Applied art appears in rows without a restart.

**Transfer**
- [ ] Export produces a manifest (status shows the byte count).
- [ ] Preview summarizes matched/ambiguous/missing against a destination folder.
- [ ] Apply creates copies without deleting anything.

**Settings / misc**
- [ ] Music root change rescans the new folder (point at a small test folder first).
- [ ] YouTube cookies browser setting persists across relaunch.
- [ ] Error log lists recent engine errors and Clear works.
- [ ] Launching with an empty `HOME` shows the "No music yet" onboarding instead of exiting.

## Memory budgets (release build)

`scripts/bench-memory.sh` samples RSS/CPU; run one scenario at a time and record
the number. The headless floor (`--self-check --memory-report`, ~44 MB) is not
the budget — these are with the window and GPU.

| Scenario | How | Budget | Measured |
|---|---|---|---|
| Idle | launch, wait 30 s, no input | ≤ 80 MB | |
| Browse | scroll the library continuously for 60 s | ≤ 140 MB | |
| Playback | play one track for 60 s | ≤ 150 MB | |
| Video | enable Video, let the first frames render, wait 30 s | ≤ 200 MB | |
| Download peak | start a download and watch until it finishes | ≤ 250 MB | |

Frame timing target: full-window scrolling at 60 fps (≤16 ms, p95). Record any
visible stutter with the action that caused it.

## Reporting

Send back: this checklist with ticks/exceptions, the budget table, and
screenshots of anything visually wrong
(`scripts/capture-native-window.sh /tmp/luno.png`). Engine-side logs from a
terminal run (`cargo run … 2>&1 | tee /tmp/luno.log`) are useful when audio or
video misbehaves.
