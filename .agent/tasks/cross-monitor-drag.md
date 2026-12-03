# Cross-monitor drag: attempt log (do not repeat failures)

Reference: the Tauri shell slides between the BenQ (1920x1080 @1x) and the
built-in Retina (1512x982 @2x) as one continuous window. The native Slint shell
must do the same: same size, no pop, no clipped fragment, no snap.

## Attempts

1. Borderless window (`no-frame`) + custom traffic lights + custom drag loop.
   FAILED: during a straddle the window server drew a clipped fragment on the
   destination screen and macOS re-fit the window (video 19:03).
2. Programmatic size guard (setFrame + visibleFrame clamp on scale change).
   FAILED: ran before NSWindow reported the new screen, pulled the window back to
   x=0 (bounce) and could move it off-screen.
3. Titlebar-overlay window (titled + titlebarAppearsTransparent +
   fullSizeContentView, native lights).
   STILL POPPED: reason turned out to be the backend resize, not the chrome.
4. Vendored i-slint-backend-winit: keep LOGICAL size on ScaleFactorChanged
   (logical = old physical / old scale; request logical x new scale).
   CORRECT in principle (trace: 1180x720 -> 2360x1440, frame constant) but the
   build tested afterwards was broken by (5).
5. Removing the size guard also deleted the post-show size re-assert -> packaged
   shell settled at 500x500 / 64x64. REGRESSION (fixed: re-assert at 120/400/1200 ms).
6. Synthetic CGEvent drags. UNRELIABLE: AppKit's title-overlay drag path ignores
   synthetic events, so they cannot reproduce the user's gesture. Do not use them
   as evidence for drag behaviour.
7. Suspend the renderer's scale adoption while a native drag is in progress
   (scale_freeze): backend stores pending scale, applies it on the next draw after
   the drag ends. CURRENT attempt.

## Rules learned
- Never delete a block without re-reading it for unrelated timers/hooks.
- Verify the packaged bundle's window size (1180x720) before claiming anything.
- The frame trace (LUNO_FRAME_LOG) is the only trustworthy measurement; synthetic
  drags are not.
8. Scale-freeze during drags (suspend ScaleFactorChanged, apply on first frame
   after movement stops; movement detected by polling the window position).
   FAILED: the programmatic move produced a double application
   (phys 4720x1898 scale=2 frame=2360x949) - the window grew to twice its
   logical size. Reverted.
   Next candidate: let Core Animation scale the existing layer for the duration of
   the drag (set contentView.layer.contentsScale immediately, redraw at the new
   scale only after the drag) instead of suppressing the event in winit.
12. Duplicate UI on both screens in the 18:55 recording: traced to a SECOND
    running instance of the same app (CGWindowList owner PID 21593 while the
    tested instance was 22398). Our pkill patterns never matched the bundle
    process name ("Luno Native" with a space), so stale instances accumulated.
    FIXED with a flock single-instance guard (second copy exits with a message).
13. External CGWindowList sampling during a drag: only one 1180x720 window, no
    duplicate surface; the apparent duplicate was (12).
14. Single-instance guard verified: one shell window (1180x720) + a hidden 64x64
    Slint utility window; no second Luno process. Any further evaluation needs a
    real mouse drag: synthetic CGEvent input does not enter AppKit's window-drag
    path, so automation cannot reproduce the gesture.
15. Hand the current frame to Core Animation at the new density (set
    contentView.layer.contentsScale on scale change). CURRENT attempt; needs a
    real-drag recording to judge. Next candidate if it still hitches: pre-warm the
    2x render surface before the cross so Slint never rebuilds it mid-drag.
16. Packaging bug: the single-instance lock blocked --self-check; fixed with
    LUNO_SKIP_SINGLE_INSTANCE=1 in package-native-app.sh.
17. Freeze v2: store the pre-drag LOGICAL size, swallow ScaleFactorChanged while the
    window is moving, and flush with frozen_logical x new_scale (never from the
    possibly-resized physical size). Verified via programmatic move: window stays
    1180x720 points on the Retina (no doubling). Real-drag judgement pending.
18. Opaque window (setOpaque true, black background, corner mask kept). FAILED:
    the translucent half on the Retina still appears (owner confirmed, fresh build).
    Transparency of the NSWindow is therefore NOT the cause. Recorded so it is not
    retried.
19. Discovered that the single-instance guard can mask new builds: opening the new
    bundle while an old instance runs just activates the old one. Launches must
    replace a running instance (or kill stale copies) before testing a fix.
NEXT (not yet tried): compare CGWindowList attributes (alpha, layer, sharing
state, bounds, store type) of the reference Tauri window and ours while both are
visible, and match the differing attribute instead of guessing at window styles.
20. CGWindow attribute comparison (reference Tauri vs ours): IDENTICAL - alpha 1.0,
    layer 0, sharing 1, store 1. Those attributes are NOT the difference.
21. Freeze v2 + layer contentsScale made the window launch at 2360x949 (double),
    i.e. a regression. Reverted main.rs/Cargo.toml/backend to the 0ef03d8d state
    (verified 1180x752 = 1180x720 content + titlebar). Do not re-apply freeze v2.
23. Cause candidate found: on ScaleFactorChanged the backend requested an inner size
    (upstream classic, and our earlier logical patch too). On macOS the window frame
    is in POINTS and already stays put; physical = logical x scale follows by itself.
    Requesting a size makes AppKit perform a real resize mid-drag -> the "resize /
    minimize" flash. The branch now dispatches ONLY the scale factor and never
    requests a size. Test build a3?? -> this one.
24. Corner-mask removal FAILED to remove the translucent half (so layer alpha is not
    the cause). Recorded.
