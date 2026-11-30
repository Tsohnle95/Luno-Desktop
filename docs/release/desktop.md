# macOS Desktop Release

Document role: canonical owner for release packaging — pinned managed
binaries, provisioning, bundle verification, signing/notarization hooks,
and rollback. Verification and CI procedure lives in
`docs/verification/desktop.md`.

Luno releases are macOS-only and retain the stable identifier
`com.ty.luno`. The Tauri bundle targets a DMG and requires macOS 13 or newer.

## Managed binaries

FFmpeg/ffprobe `7.1.1`, yt-dlp `2026.08.19`, and the persistent
`luno-ytdlp-worker` `2026.08.19` are pinned in
`release/desktop-binaries.json`. Release input must contain executable files in
`release-input/bin/`; run `LUNO_BINARY_SOURCE_DIR=release-input/bin
./scripts/provision-desktop-binaries.sh`. The script refuses placeholder or
mismatched SHA-256 values and checks each input's architecture with macOS `file`
against the manifest architecture matrix. Never download an unreviewed binary
during a build.

Each update requires a reviewed release commit containing the new version,
architecture-specific checksums, upstream license notices, and explicit human
licensing/signing approval. This is an update review, not runtime self-update.
Reviewed inputs were supplied under receipt R06: ffmpeg/ffprobe 7.1.1 built
locally from the PGP- and git-tag-verified ffmpeg.org source (LGPL-only, arm64)
and yt-dlp 2025.08.11 from the official GitHub release (checksum- and
signature-verified, universal2). On 2026-08-22 the yt-dlp pin was refreshed to
2026.08.19 (official GitHub release `yt-dlp_macos`, universal2) after the stale
2025.08.11 build was refused for nearly all current YouTube content ("The
following content is not available on this app"); the replacement's SHA-256
matches that release's published `SHA2-256SUMS`. The manifest carries the
reviewed SHA-256 values and `THIRD_PARTY_NOTICES.md` carries the exact upstream
license texts.
The inputs themselves are intentionally not committed; the release owner
re-supplies them per release, and provisioning and bundle verification fail
closed if they are absent or mismatched.

### Persistent yt-dlp worker

`luno-ytdlp-worker` (artifact kind `onedir-zip`, currently arm64) embeds yt-dlp
as a library behind a newline-delimited JSON protocol. It exists because the
pinned one-file `yt-dlp` costs ~4.5 s per launch: the bootloader unpacks ~65 MB
of Python into a fresh TMPDIR and macOS re-validates every newly written
Mach-O file, so each search/download paid full startup. The worker pays startup
once per session and answers jobs in ~0.1-1 s (measured warm `--version`:
0.11-0.21 s vs 3.9-4.8 s for the one-file binary).

- Build: `tools/ytdlp-worker/build_worker.sh` installs the pinned
  `requirements.txt` (yt-dlp 2026.08.19 + PyInstaller 6.22.3 on Python 3.12),
  runs the offline protocol tests, builds a PyInstaller onedir app, verifies
  the embedded `--version`, and writes
  `release-input/bin/luno-ytdlp-worker.zip` plus its SHA-256.
- Pin: `release/desktop-binaries.json` records the archive SHA-256, version,
  entry path, build recipe, and architecture matrix. As with the other managed
  binaries, the artifact itself is release input and updates require a reviewed
  release commit (version, checksum, notices, signing/licensing approval).
- Provisioning: `scripts/provision-desktop-binaries.sh` verifies the archive
  hash before extracting it to `src-tauri/resources/bin/luno-ytdlp-worker/`,
  then checks the entry version and architecture.
- Bundle verification: `scripts/verify-desktop-bundle.sh` fails when the
  manifest pins a worker and the bundle lacks a working, version-matching
  entry.
- Runtime: `crates/luno-core/src/process/ytdlp_worker.rs` starts one worker lazily on
  the first video search/download and stops it on shutdown. If the artifact is
  absent, unreadable, or dies, video staging falls back to the one-file CLI;
  the worker is never downloaded at runtime.
- Trust/signing: the zip is a data artifact. Extracted files run as a separate
  child process (the same model the one-file bootloader already uses for the
  Python it extracts); nothing is loaded into the app's address space. A
  clean, quarantined-machine Gatekeeper/notarization check remains part of
  release review.
- Architecture: the artifact is built on an arm64 Python, so it is arm64-only.
  x86_64 runs fall back to the CLI until a universal2 worker is built and
  reviewed.
- Startup budget (release review): warm `--version` under 500 ms; job overhead
  under 300 ms excluding network. `scripts/bench-ytdlp.sh` reports both and
  also checks that no shared `_MEI*` trees appear.

All managed helpers now run with a private per-child TMPDIR that the app
deletes after the child is reaped, and startup sweeps stale trees older than a
day. A killed one-file yt-dlp can therefore no longer leak its ~65 MB
extraction tree.

## App icon

The master artwork is `src-tauri/icons/app-icon.png` (1024×1024). Generate the
bundle set with `npx tauri icon src-tauri/icons/app-icon.png`. It writes the
32/128/128@2x PNGs, `icon.icns`, `icon.ico`, and a 512×512 `icon.png`
derivative; `bundle.icon` in `src-tauri/tauri.conf.json` lists the subset the
bundle uses. The generator also emits extra platform artifacts (64×64, the
Windows `Square*`/`StoreLogo` PNGs, and `android/`+`ios/` trees) into
`src-tauri/icons/`; this macOS-only repo commits only the entries above, so
prune the extras before committing. `icon.png` is a generated derivative, not the
master — always regenerate from `app-icon.png`, never from `icon.png`, or the
iconset silently loses resolution. Tauri's default is an empty icon list, which
bundles no icon at all (macOS shows its generic app icon); `bundle.icon` must
stay populated or `CFBundleIconFile` disappears from the bundle. macOS reads
`CFBundleIconFile` (`icon.icns`). Regenerate and commit the set whenever the
master art changes.

## Gates

Run `./scripts/verify-desktop-bundle.sh '<Luno Desktop.app>'` after building. It checks
the bundle manifest, notices, executable bits, checksums, tool versions,
architecture, the presence of the bundle icon, and a clean-machine smoke with
developer `PATH` unavailable.
Missing or tampered tools, or missing inspection tools, are blocked/inconclusive
and never pass; application services must surface degraded media behavior.

Signing and notarization are CI hooks. The release workflow fails without
`APPLE_SIGNING_IDENTITY`; certificate, Apple ID, team, and notarization secrets
are supplied by the release owner. Signing/notarization cannot be verified on
non-macOS machines and is an inconclusive receipt until macOS CI completes.
The workflow also requires `APPLE_ID`, `APPLE_PASSWORD`, and `APPLE_TEAM_ID`;
none of these credentials are stored in the repository.

## Unsigned preview releases

The `v0.1.0` macOS Preview is an explicitly approved unsigned prerelease for
Apple Silicon (arm64), requiring macOS 13 or newer. It is not Developer ID signed
or notarized; an ad-hoc linker signature is not a trusted developer signature.
The signed CI workflow and stable-release requirements above remain in force.
Do not present this preview as a signed stable release or an Intel/universal app.

## Native shell development bundle

`scripts/package-native-app.sh` assembles `dist-native/Luno Native.app` from the
native release binary, the pinned managed media binaries and the app icon. It
uses the distinct identifier `com.ty.luno.native` so it coexists with the Tauri
app during the migration, and it is ad-hoc signed: a development artifact, not
a release. The `com.ty.luno` handover, Developer ID signing/notarization, the
update path and the Tauri deprecation belong to the Phase 6 cutover; this
bundle exists so the native shell can be launched and validated from Finder.
The identifier handover, signing/notarization and rollback plan are recorded
in `docs/decisions/native-shell-cutover.md`.

Per-platform managed binaries are pinned separately:
`release/desktop-binaries.json` (macOS, provisioned) plus
`release/desktop-binaries.windows.json` and `.linux.json`, which are
deliberately `"status": "unprovisioned"` templates: Windows needs a native
download helper (the macOS one is a POSIX shell script) and both platforms
need pinned ffmpeg/yt-dlp/worker builds and license notices. No package may
consume them until they are provisioned.

`scripts/verify-native-binaries.sh --platform <os> --bin-dir <dir>` fails
closed: an unprovisioned manifest, a missing `sha256`, a hash mismatch, a
missing binary or a missing exec bit is an error. For `kind: "onedir-zip"`
artifacts (the yt-dlp worker) the pinned hash covers the source ZIP, which is
not kept in `bin/`; the verifier checks the documented entry point and says
plainly that the ZIP pin is not re-checkable.

`scripts/provision-native-binaries.sh --platform <os> --out <dir>` (optionally
`--input`, `--manifest`) stages a platform's pinned binaries with sha256
verification; it refuses an `unprovisioned` manifest, a missing pin or a hash
mismatch. Provisioned inputs are then packaged by
`scripts/package-native-portable.sh`, which also accepts a `--helper` binary to
place the native download helper in the layout's `bin/`.

`scripts/package-native-portable.sh` assembles the Windows/Linux layouts
(`luno-native-<version>-<platform>-x86_64/` with the release binary, an empty
`bin/` for managed binaries, a README and a `.desktop` entry on Linux). It
refuses to copy the pinned macOS binaries onto another platform: per-platform
managed binaries are not provisioned yet (`release/desktop-binaries.json` pins
macOS), so Windows/Linux downloads and previews stay unavailable in those
layouts until P5.4 provisions and verifies them. MSI/deb/AppImage packaging is
likewise pending; CI uploads the release shell **and** its native download helper per platform
(`luno-native-<os>` artifacts); managed media binaries stay out until their
per-platform manifests are provisioned.

Build with Node 26 or newer (the `.node-version` floor) and Rust stable using
`npm run tauri -- build --bundles app,dmg`. Verify the application inside the
mounted DMG with `scripts/verify-desktop-bundle.sh`, check its application
identifier and version, and compare its executable with the verified build.
Publish the DMG as `Luno-Desktop-v0.1.0-macOS-arm64.dmg` with a `SHA256SUMS.txt`
asset on a GitHub prerelease whose tag points to the reviewed source commit.

The release page uses `docs/assets/releases/luno-desktop-banner.svg` and
`download-macos.svg`, with its durable body in `release/notes/v0.1.0.md`.
It must disclose architecture, minimum macOS, signature/notarization status,
installation steps, and the DMG checksum. Updates replace the application bundle;
they must never instruct users to delete their music or application data.

## Native shell cutover runbook

Execute only after the parity/budget gate in
`docs/decisions/native-shell-cutover.md` is signed off and the Windows/Linux
story is at least CI-verified. The steps are ordered; each produces a receipt.

1. **Preconditions.** Clean tree, `npm run verify`, engine/native/helper tests,
   `npm run build`, and a recorded release-build budget table. Confirm the
   release owner's Apple credentials are available (they are never stored here).
2. **Build the native app with the stable identifier.**
   ```bash
   LUNO_NATIVE_BUNDLE_ID=com.ty.luno LUNO_NATIVE_VERSION=<version> \
     ./scripts/package-native-app.sh
   ```
   The script builds the shell and the native download helper, copies the
   pinned media binaries, writes the Info.plist, and runs a bundled smoke check.
3. **Re-sign for release.** The script's signature is ad-hoc and development
   only. Re-sign the finished bundle with Developer ID and the hardened runtime:
   ```bash
   codesign --force --deep --options runtime --timestamp \
     --sign "Developer ID Application: <owner>" "dist-native/Luno Native.app"
   codesign --verify --deep --strict "dist-native/Luno Native.app"
   ```
4. **Notarize and staple.**
   ```bash
   ditto -c -k --keepParent "dist-native/Luno Native.app" "Luno-Native-<version>.zip"
   xcrun notarytool submit "Luno-Native-<version>.zip" --wait \
     --apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$APPLE_TEAM_ID"
   xcrun stapler staple "dist-native/Luno Native.app"
   spctl --assess --type execute -vv "dist-native/Luno Native.app"
   ```
   `spctl` must say `accepted`; a notarization failure is a stop, not a retry
   loop.
5. **Verify contents.** `./scripts/verify-native-binaries.sh --platform macos
   --bin-dir "dist-native/Luno Native.app/Contents/Resources/bin"` must pass,
   and the bundled probes (`--self-check --memory-report`, `--download-check`,
   `--video-check`) must produce their normal output using
   `Contents/Resources/bin`.
6. **Handover facts.** `com.ty.luno` now belongs to the native app. The Tauri
   app must not ship in the same release. Both read/write the same
   `~/Library/Application Support/com.ty.luno` data; no migration step is
   required, and the release note must say the old app should be removed
   before installing (two bundles cannot share the identifier).
7. **Publish.** DMG/ZIP as `Luno-Native-<version>-macOS-arm64.*` with a
   `SHA256SUMS.txt`, release notes built from `release/notes/`, disclosing
   architecture, minimum macOS, signature/notarization, and update instructions.
   Updates replace the bundle; they never touch the user's music or settings.
8. **Retire the Tauri shell.** After the release is stable, remove the React
   shell and Tauri bridge from the release pipeline (the engine and native shell
   stay), update the router docs, and keep the last Tauri DMG published for one
   cycle as the rollback artifact. Data remains forward-compatible; caches
   regenerate from scans.

## Rollback

Keep the last signed DMG and the known-good Python/PyInstaller release. If a
Tauri release fails migration or packaging gates, distribute the Python build,
preserve user data and legacy configuration, and do not overwrite the Tauri
bundle. Resume Tauri rollout only after a reviewed correction passes the clean
machine, signature, checksum, and user-data rollback gates.
