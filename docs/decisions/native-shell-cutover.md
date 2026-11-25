# Native shell cutover

Status: accepted for execution, phase-gated. Each step below requires its
evidence before the next starts.

## Context

The migration replaces the Tauri (React + WebView) shell with the native
Slint shell (`apps/luno-native`) over the same Rust engine
(`crates/luno-core`). The engine and the path-free `luno.library.export` v1
contract are unchanged; only the presentation layer moves. macOS 13+ is the
current release target; Windows and Linux follow Phase 5.

Two constraints shape the cutover:

- `com.ty.luno` is the stable identity: bundle id, app-data directory,
  media-key registration, TCC permissions, and the user's settings file.
- The Tauri shell must stay buildable and shippable until parity is signed
  off, so both apps coexist during the migration.

## Decision

1. **Coexistence identity.** Development/beta bundles of the native shell use
   `com.ty.luno.native` (`scripts/package-native-app.sh`). The native shell
   still reads and writes the `com.ty.luno` data directory, so settings,
   favorites, the Discovery key, caches and the library carry over without
   migration.
2. **Parity and budget gate.** The identifier handover happens only after the
   A1–A9 parity items pass on the release build and the P0.4/P0.7 memory
   budgets are measured on that same binary. Headless green tests are
   necessary but not sufficient; live GUI validation is part of the gate.
3. **Single-release handover.** In one release the native app adopts
   `com.ty.luno` and the Tauri app is retired, with both facts stated in the
   release note. No two installs share the identifier simultaneously.
4. **Signing and notarization.** Release builds use Developer ID Application
   with the hardened runtime, are notarized with `notarytool`, and are
   verified with `spctl` in CI. The ad-hoc dev bundle is never published.
5. **Updates.** Releases are manual downloads until an updater lands (P6.3).
   The Tauri updater configuration is not carried over silently.
6. **Rollback.** The last Tauri release stays available for one release
   cycle. Data remains forward-compatible: the settings file shape is
   unchanged and library caches regenerate from scans.

## Consequences

- Media-key registration, TCC permissions and any login-item entry follow the
  bundle id, so the handover resets them once; the release note must say so.
- File associations (audio/video) must be re-pointed in the handover release.
- Windows/Linux data directories follow platform conventions
  (`%APPDATA%\com.ty.luno`, `$XDG_DATA_HOME/com.ty.luno`) instead of the
  provisional `~/.luno`; a legacy read path is required if beta installs
  exist there.
- The native shell loses the WebView's automatic GPU/OS integration; the
  Slint with windows/artwork buffers are owned by the shell, which is what
  makes the memory budgets attainable.

## Open questions

- Auto-update mechanism and signing-key custody for Windows/Linux.
- Whether the handover release keeps the Tauri bundle as a "classic" option.
