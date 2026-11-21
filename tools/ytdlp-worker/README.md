# Persistent yt-dlp worker

One long-lived yt-dlp process per app session, speaking newline-delimited JSON
over stdin/stdout. It exists because the pinned one-file `yt-dlp` costs ~4.5 s
per launch (PyInstaller unpacks ~65 MB and macOS re-validates each fresh Mach-O
file); the worker pays that once and then answers jobs in ~0.1-1 s.

## Build

```sh
./tools/ytdlp-worker/build_worker.sh            # uses python3 on PATH
./tools/ytdlp-worker/build_worker.sh /path/to/python3.12
```

The script creates a venv, installs the pinned `requirements.txt`
(yt-dlp 2026.08.19 + PyInstaller 6.22.3), runs the offline tests, builds a
PyInstaller **onedir** app, verifies the embedded `--version`, packages it with
`ditto`, and prints the sha256 and byte size. Output:
`release-input/bin/luno-ytdlp-worker.zip`.

Then provision and verify:

```sh
LUNO_BINARY_SOURCE_DIR=release-input/bin ./scripts/provision-desktop-binaries.sh
./scripts/verify-desktop-bundle.sh "/path/to/Luno Desktop.app"
```

`release/desktop-binaries.json` pins the archive; update version + sha256 +
architectures + the build recipe together in a reviewed release commit. The
zip is release input and is not committed.

## Tests

```sh
# Offline protocol tests (mocked yt-dlp, no network)
python3 -m unittest discover -s tools/ytdlp-worker/tests -q

# Client ↔ real worker round trip (needs the provisioned artifact + network)
cargo test --manifest-path src-tauri/Cargo.toml --lib provisioned_worker_round_trip -- --ignored --nocapture

# Startup + leak benchmark
./scripts/bench-ytdlp.sh
```

## Protocol

Requests (one JSON object per line):

- `{"id":"1","op":"search","query":"artist title","limit":8}`
- `{"id":"2","op":"download","url":"https://…","destination":"/abs/file.mp4","ladder":"…","ffmpeg_dir":"/…/bin","progress":true}`
- `{"id":"2","op":"cancel"}`
- `{"op":"ping"}`, `{"op":"shutdown"}`
- `--version` prints the embedded yt-dlp version (used by provisioning).

Events: `ready`, `plan`, `progress`, `done` (`results` or `path`), `error`,
`cancelled`, `pong`. stdout carries protocol lines only; Python's stdout is
redirected to stderr so yt-dlp output cannot corrupt the stream.

## Notes

- arm64 only in the current build (PyInstaller host build). x86_64 falls back
  to the one-file CLI; a universal2 build needs a universal Python and a repeat
  of the release review.
- The worker runs as a child process with an isolated TMPDIR that the app
  deletes after the child exits; it is never loaded into the app.
- Licensing: see `release/THIRD_PARTY_NOTICES.md` → `luno-ytdlp-worker`
  (yt-dlp Unlicense, Python PSF, PyInstaller GPL-with-exception, deps).
