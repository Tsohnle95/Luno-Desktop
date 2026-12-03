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
25. Conventional titlebar (drop fullSizeContentView, normal chrome) FAILED visually
    and functionally (owner rejected the look); reverted.
26. Window shadow off (`setHasShadow:false`) FAILED: the 21:39 recording still
    shows the translucent half. The shadow is not an alpha source. Reverted.

## 120 fps recording analysis (recording 21:39, OBS canvas of both displays)

Evidence, not inference: `ffmpeg` decoded all 1750 frames (1920x1080, 120 fps,
14.58 s). OBS fitted both displays into one canvas; the seam between the two
sources is x~927, left source = Retina (2x), right source = BenQ (1x).

27. What the frames actually show at a crossing:
    - Frame n=596: the window straddles the seam. Left (Retina) half: the app is
      drawn translucent - the wallpaper gradient is visible *through* the sidebar
      rows and the table. Right (BenQ) half: opaque, full colour.
    - Frame n=600: the far half suddenly shows the whole window re-rendered at a
      smaller scale, offset, and washed out - a stale, scaled copy of the window
      laid over the live one.
    - Frame n=608: the far half is crisp and opaque again; the two halves line up.
    Frame-diff ranking over the whole clip puts three clusters at t=4.99-5.09,
    7.74-7.84 and 10.99-11.12 - each ~12 frames (100 ms) - one per crossing.
    So the glitch is not a persistent render mode: it is a ~100 ms window where
    the app has *not repainted at the new backing scale*, and the window server
    composites the stale surface. The "inversion" the owner describes is which
    half is stale at that instant.

28. Root cause this points at (new, and consistent with every prior failure):
    we drag with `performWindowDragWithEvent:`, which enters AppKit's modal drag
    loop. That loop stops servicing the main queue, so an IN-PROCESS renderer
    cannot rasterise while the window moves. Nothing needs a repaint while the
    window slides inside one display, so the stall is invisible there; the one
    moment a repaint is mandatory is the backing-scale change at the display
    boundary. The reference (Tauri) does not show this because its web content is
    rendered out of process and keeps painting while the drag loop runs.
    FIX ATTEMPT: replace the native drag loop with a 4 ms pointer pump
    (`NSEvent.mouseLocation` + `setFrameOrigin:`), which keeps the run loop live
    so the shell can repaint during the drag; the pump also writes
    /tmp/luno-drag.log (one line per tick: pointer, window frame, screen,
    backingScaleFactor, layer contentsScale) so the next crossing can be matched
    against a recording instead of inferred from video.

## Do not repeat

- `setHasShadow:false`, corner-mask removal, CA layer contentsScale hand-off,
  freeze-v2 pre-drag size, conventional titlebar, borderless+no-frame.
- Judging a build while a stale instance is running: the single-instance guard
  makes the old binary answer the launch.

### Result of attempt 28 (verified, not inferred)

The pointer pump works and can be driven from this session (synthetic CGEvents do
reach Slint's own pointer handlers; only AppKit's drag loop ignored them). A
scripted crossing now reproduces the gesture end to end, and the shell's own
trace records it:

- `size=1180.0x720.0` on every sample before, during and after the crossing: the
  window still never resizes.
- `w` advances by exactly the pointer delta each tick: the window tracks the
  cursor with no hop at the hand-off.
- `scale` flips 1 -> 2 at the crossing and `layer` (contentView.layer.contentsScale)
  follows within one sample; 4 of 557 samples read the pre-flip value, no flapping.
- Pixel proof that the shell now paints during the drag: a `screencapture -D 2`
  taken mid-motion with the window straddling shows the Retina half at full 2x -
  crisp glyphs and artwork, fully opaque, correct layout (before, an unpainted
  surface at the old scale is what looked translucent/scaled).

Trace: /tmp/luno-drag.log (append-only, one line per 4 ms pump tick, `LUNO_DRAG_LOG=0`
disables). Remove the pump/trace once the owner confirms on real hardware.

29. Frame-accurate reading of the ghost (recording 21:38:28, 120 fps, OBS canvas of
    both displays). At t=10.55 s the window straddles the seam: the half on the
    display it is ENTERING is drawn as a semi-transparent copy of the same
    content at a smaller scale (the hero text "All Music" shows as a washed-out
    "usic" continuing past the seam), while the half on the display it is leaving
    is fully opaque. That is the "inversion" the owner describes, and it is a
    compositor ghost, not a layout change.
    Shell-side trace during the owner's own drags (4 ms sampling, real mouse):
    window size constant (1180x720), window position tracks the pointer with no
    hop, backing scale and layer contentsScale hand over within 8-12 ms. So the
    shell's numbers are clean - the ghost is in how the window is composited.
30. Cause candidate that has NEVER been tested on a fresh binary: the window is
    declared non-opaque (`setOpaque:false` + clear background). Attempt 18 changed
    this, but that test ran while a stale single instance was still answering the
    launch (discovered in attempt 19), so the result was invalid. A window with an
    alpha channel is exactly what produces a translucent far half, and the
    reference (Tauri) window is opaque by default.
    CHANGE: window opaque + black background, content layer opaque, corner mask
    restored (cornerRadius 12, masksToBounds) so the rounding is unchanged.
    Known risk to watch: with an opaque window the clipped corners can render as
    dark wedges instead of showing the desktop.
    COULD NOT VERIFY LIVE: both displays went to sleep during the test window
    (BenQ capture came back fully black), so this one is judged by the owner.

31. Opacity result: the translucent half is GONE (owner confirmed). New symptom:
    while dragging, the window does not appear on the second display until the
    pointer crosses onto it, and at the threshold it flips back and forth
    violently.
32. Cause, measured: a window is only composited on the display that owns it.
    Measured with the shell's own mouseless sweep (LUNO_AUTODRAG): at x=-382 the
    log reports `screen=Built-in Retina Display`, and a screencapture of that
    display taken at the same instant is pure wallpaper - no window pixels at
    all. Programmatic moves (setFrameOrigin from the pump, or an Accessibility
    sweep) never produce the AppKit window DRAG IMAGE, so the non-owning display
    has nothing to show. The earlier translucent "ghost" was that drag image, and
    it was translucent because the window was non-opaque.
33. Therefore: real AppKit drag + opaque window is the combination the reference
    has. `performWindowDragWithEvent:` is restored (the pump now sits behind
    LUNO_DRAG_PUMP=1), keeping the opaque window from attempt 30. The pointer pump
    is demoted to a diagnostic, not the default path.

Tools now available for future rounds (all mouseless, no cursor contention):
    /tmp/axsweep.swift  /tmp/axlist.swift   Accessibility move of a window
    /tmp/dd.swift <owner> <x> <steps>       synthetic drag aimed at one owner
    LUNO_AUTODRAG=<ms>                      in-app window sweep with trace
