# Cross-monitor drag: complete attempt log (do not repeat failures)

Goal: the native Slint shell slides between the BenQ (1920x1080 @1x) and the
built-in Retina (1512x982 @2x) as one continuous, solid window - same size, no
pop, no ghost, no gap, no flip-flop at the threshold, crisp text on both.

Numerals are stable IDs. Anything marked FAILED or INVALID must not be retried
without new evidence.

## A. Window style / chrome

1. Borderless window (`no-frame`) + custom traffic lights + custom drag loop.
   FAILED: clipped fragment on the destination screen; macOS re-fit the window.
2. Programmatic size guard (setFrame + visibleFrame clamp on scale change).
   FAILED: ran before NSWindow reported the new screen, pulled the window back to
   x=0 (snap-back) and could push it off-screen.
3. Titlebar-overlay window: titled + `titlebarAppearsTransparent` +
   `fullSizeContentView` (style bit 15) + native traffic lights. KEPT: this is the
   shape the reference has. It still popped, but the cause was the backend resize
   (4), not the chrome.
4. Conventional titlebar (drop fullSizeContentView, ordinary chrome). FAILED: the
   owner rejected the look immediately and it did not fix the pop. Reverted.
5. Window shadow off (`setHasShadow:false`). FAILED: the translucent far half was
   still there in the 21:39 recording. The shadow is not the alpha source.
   Reverted.
6. Corner mask removed (cornerRadius 0, masksToBounds false). FAILED: did not
   remove the translucent half, so layer alpha is not that cause. Reverted.
7. Window declared non-opaque (`setOpaque:false` + clear background) - the long
   standing state. This IS the translucency cause; see 18.

## B. Backing-scale handling in the vendored winit backend

8. Request logical x new scale on `ScaleFactorChanged`. Correct in principle
   (trace: 1180x720 -> 2360x1440 physical, frame constant in points) but the build
   tested afterwards was broken by 9.
9. Deleting the size guard also deleted the post-show size re-assert -> packaged
   shell settled at 500x500 / 64x64. REGRESSION, fixed by re-asserting the size.
   NOTE: those re-assert timers are Slint timers created before `ui.run()` and
   they never fire (see 27), so this "fix" is inert.
10. Scale-freeze v1: suspend scale adoption during a drag. FAILED: programmatic
    move produced a double application (physical 4720x1898 at scale 2, frame
    2360x949) - the window grew to twice its logical size. Reverted.
11. Freeze v2: store the pre-drag LOGICAL size, swallow ScaleFactorChanged while
    the window moves, flush with frozen_logical x new_scale. Verified for the size
    (1180x720 points on the Retina), but combined with 12 it made the window
    launch at 2360x949. REVERTED to 0ef03d8d. Do not re-apply freeze v2.
12. Hand the frame to Core Animation on scale change
    (`contentView.layer.contentsScale`). INVALID as a fix: it was the other half
    of the 2360x949 regression. Do not repeat.
13. `ScaleFactorChanged` now dispatches ONLY the scale factor and never requests an
    inner size. KEPT. On macOS the frame is in points and already stays put;
    requesting a size makes AppKit perform a real resize mid-drag. Confirmed by
    trace: window frame constant at 1180x720 through every crossing.

## C. Suspected window-server / compositing causes

14. Two windows on both screens (18:55 recording). Cause: a SECOND running
    instance (two owner PIDs), because `pkill -f luno-native` never matches the
    bundle process name "Luno Native". FIXED with a flock single-instance guard.
    Consequence: any build judged while a stale instance runs is INVALID - the old
    binary answers the launch. Kill by bundle name before every test.
15. CGWindowList attribute comparison against the reference Tauri window while both
    visible: IDENTICAL (alpha 1.0, layer 0, sharing 1, store 1). Those attributes
    are not the difference.
16. Duplicate surface check during a drag: only one 1180x720 window. Nothing wrong
    there.

## D. 120 fps recordings (frame-level evidence)

17. Recording 21:39 (1750 frames, 120 fps, OBS canvas of both displays):
    - n=596: window straddles the seam. Retina half drawn TRANSLUCENT (wallpaper
      visible through sidebar and table). BenQ half opaque.
    - n=600: far half shows the whole window re-rendered smaller, offset, washed
      out - a stale scaled copy.
    - n=608: both halves crisp and opaque again.
    Three bursts of ~12 frames (100 ms) at t=4.99-5.09, 7.74-7.84, 10.99-11.12.
    Conclusion: at the crossing the shell has not repainted at the new backing
    scale, and the window server composites the stale surface.
18. Recording 21:38:28, t=10.55: the far half is a semi-transparent copy of the
    SAME content at a smaller scale (hero "All Music" continues as a washed-out
    "usic"), while the half being left is solid. This is the owner's "inversion".
    Shell-side trace during the owner's REAL drags (4 ms sampling): size constant
    1180x720, position tracks the pointer exactly, backing scale and layer
    contentsScale hand over within 8-12 ms. The shell's numbers are clean; the
    artifact is in compositing.

## E. Opacity (the translucency fix, finally valid)

19. Opaque window, FIRST attempt: judged FAILED at the time, but that test ran
    while a stale instance was answering the launch (14), so the result was
    INVALID - not evidence.
20. Opaque window, second attempt on a clean binary: window `setOpaque:true` +
    black background, content layer `setOpaque:true`, corner mask restored
    (cornerRadius 12, masksToBounds). RESULT: the translucent half is GONE
    (owner confirmed). KEPT.

## F. Dragging mechanism

21. `performWindowDragWithEvent:` (AppKit's own drag loop). Original state. Its
    modal loop stops servicing the main queue, so an in-process renderer cannot
    rasterise during the drag - which matters exactly once, at the backing-scale
    change. This is the state at 17/18.
22. 4 ms pointer pump (`NSEvent.mouseLocation` -> `setFrameOrigin:`) replacing
    `performWindowDragWithEvent:`, so the run loop stays live. VERIFIED working:
    the shell repaints at 2x mid-drag (a mid-motion Retina capture is crisp), size
    constant, position exact, scale/layer hand-off in 8-12 ms. BUT it loses the
    AppKit window DRAG IMAGE - see 24 - and the owner then reported the window not
    appearing on the second display and violent flip-flopping at the threshold.
23. Repaint on display change (`request_redraw` when the window's screen or
    backing scale changes, plus a follow-up 60 ms later). Added while chasing 22's
    symptom; kept, harmless, and required by any programmatic move.
24. Measured the real cause of "doesn't appear on the second display": a window is
    composited only on the display that OWNS it. With the shell's own mouseless
    sweep, at x=-382 the log reports `screen=Built-in Retina Display` while a
    screencapture of that display at the same instant is pure wallpaper - zero
    window pixels. A programmatic move (pump or Accessibility) never produces the
    AppKit drag image, so the non-owning display has nothing to draw. The earlier
    translucent "ghost" WAS that drag image, translucent only because the window
    was non-opaque (7/19).
25. Restore `performWindowDragWithEvent:` while keeping the opaque window (20).
    Rationale: real AppKit drag = drag image exists; opaque window = drag image is
    opaque. This is the combination the reference has. The pump survives behind
    `LUNO_DRAG_PUMP=1` as a diagnostic. CURRENT BUILD. Owner reports: "a weird
    resizing thing at the threshold" - see 21's residue.

## G. Facts about the platform that cost time

26. Synthetic CGEvents do not drive AppKit's window-drag path, so they cannot
    reproduce the gesture for 21/25. They DO reach Slint's own pointer handlers,
    which is why 22 could be driven from a script.
27. Slint timers created BEFORE `ui.run()` never fire in this app, and
    `invoke_from_event_loop` queued from a std::thread before the loop is running
    is delivered to nobody. Any deferred work must be started from inside a
    callback that runs on the live loop.
28. Automation hazards: other apps sit at the same coordinates, so a synthetic
    click can hit and drag the wrong window (happened: a "drag" moved a terminal's
    window and produced a meaningless recording). Always target an owner name,
    verify the drag actually moved OUR window (the trace says so), and prefer the
    mouseless tools below.

## H. Do not repeat (short list)

- 1 borderless/no-frame, 2 size guard, 4 conventional titlebar, 5 shadow off,
  6 corner-mask removal, 10 freeze v1, 11 freeze v2, 12 CA contentsScale hand-off.
- 14 judging a build with a stale instance running.
- 22 using a programmatic move as the production drag path (no drag image).
- 26 treating synthetic events as evidence for AppKit drag behaviour.

## I. Mouseless tools (no cursor contention)

    /tmp/axsweep.swift <owner> <fromX> <toX> <steps> <delayMs>  move via Accessibility
    /tmp/axlist.swift <owner>                                   list AX windows
    /tmp/dd.swift <owner> <x> <steps>                           synthetic drag at one owner
    /tmp/scr.swift, /tmp/bounds2.swift, /tmp/winfo.swift        displays / window bounds
    LUNO_AUTODRAG=<ms per pass>                                 in-app self sweep + trace
    LUNO_DRAG_PUMP=1                                            pointer pump instead of AppKit drag
    /tmp/luno-drag.log                                          drag trace (4 ms per line)

## J. Round of 00:40 recording (native drag + opaque window)

34. Owner reports a "weird resizing thing" at the threshold, visible when the
    frames are slowed. Measured on the recording (120 fps, OBS canvas):
    - window on-canvas width: 555 px while the flip has not happened, then
      562 -> 646 px in ONE frame (frame 313 -> 314, 8 ms), settling at ~670 px.
      That single-frame step is the content being re-rasterised at 2x at the
      instant the window's own screen changes.
    - the window FRAME never changes: polled CGWindowList at 120 Hz across a full
      crossing, `w=1180 h=720` on every sample.
    - backend event log is clean and ordered: `scale new=2` followed immediately by
      `resize phys=2360x1440 scale=2 logical=1180x720` (and the mirror on the way
      back). Slint is never handed a physical size with a stale scale, so the
      layout is not being computed at the wrong scale.
    CONCLUSION: no resize and no mis-scaled layout; the step is the density change
    itself landing in a single frame while the window straddles the seam.
    Instrumentation added: the vendored backend appends every
    ScaleFactorChanged/Resized with physical size, scale and logical size to
    /tmp/luno-scale.log.
    NEXT (not yet tried): defer the density change while the window straddles two
    displays and apply it once the window is (mostly) on one of them, so the
    re-rasterisation happens away from the seam instead of in front of the owner.

35. Cross-checked the REFERENCE app with the same instruments (mouseless, so the
    comparison is fair): the Tauri window was placed at the same straddling
    position via Accessibility. Result: it is composited on the Retina only - the
    BenQ shows another app where its other half should be. So "the display that
    does not own the window shows nothing" is macOS behaviour, not our bug; what
    fills that display during a REAL drag is the AppKit drag image (see 24/25).
36. The remaining visible defect on the 00:40 recording is a single-frame step at
    the flip: frames 312/313 vs 314/315 (8 ms apart) show the whole UI changing
    apparent size at once, while the window frame is constant. Candidate this
    implicates: the shell adopts the new backing scale *during* the drag, so its
    content changes density while macOS is still presenting the drag image taken
    at the old density. Not yet confirmed - needs the geometry log from a real
    drag (see below).
    INSTRUMENTED (current build): every ScaleFactorChanged/Resized appends
    physical size, scale and logical size to /tmp/luno-scale.log, so one real
    drag answers whether the shell re-rasterises mid-drag.
    NEXT (designed, not implemented): suppress the scale adoption while AppKit's
    drag loop is running and apply it on the first frame after the drag, so the
    content never changes density underneath the drag image.

37. Confirmed from the owner's real drag (geometry log, 18 lines): the shell adopts
    a new backing scale FOUR times inside one drag, each time re-rasterising the
    content while macOS is presenting the window drag image. That is the resize
    the owner sees at the boundary.
    FIX (implemented, this build): the shell sets LUNO_DRAGGING=1 for the duration
    of `performWindowDragWithEvent:`; the vendored backend then holds back every
    ScaleFactorChanged/Resized instead of dispatching it, and applies the newest
    geometry on the first RedrawRequested after the drag (plus one follow-up redraw
    80 ms later in case the dropped window has not settled on its display yet).
    VERIFIED in isolation: with the hold active, a full crossing logs
    `scale new=2` / `scale new=1` only - no resize is adopted, the window stays
    1180x720 points and the content is rasterised once. With no drag in progress the
    normal path still adopts the scale (`resize phys=2360x1440 scale=2
    logical=1180x720`), so ordinary window moves are unaffected.
    NOT YET VERIFIED: the apply-on-release path, which needs a real drag gesture.

38. WHY the hold in 37 never engaged: the owner drags the window by its native
    titlebar strip, which AppKit handles itself - `begin_window_drag` (our Slint
    handler) is never called, so LUNO_DRAGGING was never set. The 01:12 log proves
    it: during the owner's drags the shell adopted seven scale changes with
    resizes, and there is not a single "deferred apply" line.
    FIX: the app now watches the physical mouse button on an 8 ms timer and sets
    LUNO_DRAGGING while any button is held. That covers every drag path (native
    titlebar, our own handler, any future one) without depending on where the
    press landed. While AppKit's drag loop owns the run loop the timer stops
    firing and the flag simply stays set; the first tick after the drag clears it
    and requests the frame that adopts the held-back geometry.
    VERIFIED: launched with a deliberately stale LUNO_DRAGGING=1, the watcher
    cleared it and a subsequent crossing adopted the scale normally
    (`resize phys=2360x1440 scale=2 logical=1180x720`), so the watcher is live and
    owns the flag.
    STILL UNVERIFIED: the held-during-drag + apply-on-release behaviour, which
    needs one real gesture.

39. ROOT CAUSE FOUND (owner's report of "app in the top-left corner, rest black",
    plus "zoomed in massively" going the other way). The geometry log caught the
    exact line:
        resize phys=1180x720 scale=2 logical=590x360
    macOS reports the OLD pixel size for a frame after the backing scale changes.
    The backend interpreted that stale pixel size at the NEW scale, so Slint laid
    the window out at 590x360 logical - half size - and drew the UI into the
    top-left quarter with black elsewhere. Going 2x -> 1x the same staleness gives
    the double-size "zoomed in massively" frame. Intermittent because it depends on
    which of the two events is delivered first.
    Upstream corroboration: slint-ui/slint#5509 "With winit 0.30 on macOS we don't
    always get a resize event ... the first RedrawRequested event will operate on
    the wrong surface size" (same class of stale-surface artifact).
    FIX: the backend now keeps the window's POINT size as the stable quantity
    (`believed_logical`). On a resize that arrives with a different backing scale,
    it discards the reported pixel size and re-derives it as points x new scale,
    so the logical size can never halve or double. Draw-time catch-up and the
    deferred apply also use points x scale instead of `surface_size()`, which is
    itself stale in exactly this window.
    VERIFIED on a full crossing in both directions: log shows
    `scale-change resize 1180x720 at scale 1->2: using point size 1180x720`
    followed by `resize phys=2360x1440 scale=2 logical=1180x720`, and ZERO
    half-size or double-size layouts (previously 11 in one run).
    The drag-time scale hold (37/38) stays: it keeps the density from changing
    under the drag image. The two fixes are independent.

40. Why the hold still never engaged (again): it was driven by a Slint timer, and
    AppKit's window-drag loop does not run the app's timers - the flag could only
    ever be set *before* the drag started or *after* it ended. The 01:33 log shows
    the scale adopted five times inside the owner's drags with no hold in effect.
    FIX: the button state is now polled on a plain thread (4 ms) through
    `CGEventSourceButtonState`, which is a C query that works while the drag loop
    owns the run loop, and it flags the backend through a new
    `i_slint_backend_winit::set_drag_active` (the backend is now a direct
    dependency, exported from its crate root). Releasing the button also asks for
    the frame that adopts the held-back geometry.
    VERIFIED: with no button held, crossings still adopt the scale normally
    (`scale-change resize ... using point size ...` then `resize phys=2360x1440`),
    so the flag is not stuck; the drag-active transition is traced to
    /tmp/luno-scale.log as `drag active=true/false`.
    Also confirmed in the same log: the stale-size repair from 39 holds - every
    resize now carries logical=1180x720, none halved or doubled.

41. Owner's screenshot after a real drag showed the app laid out for 590x360 inside a
    1180x720-point window again (content in the top-left, black elsewhere). The
    draw-time trace caught the exact frame:
        draw sizes inner=1180x720 surface=1180x720 scale=2 believed=1180x720 self=2360x1440
    i.e. Slint renders a 2360x1440 frame into a surface the window server has not
    resized yet. NOTE: `inner_size()` and `surface_size()` agree on the stale value,
    so neither can be used to detect it - the mismatch is between the window and what
    the UI was laid out for.
    FIX: `draw()` refuses to render into a mismatched surface. It requests a redraw and
    skips the frame; the surface catches up within a frame or two, so the skip is
    invisible while the quarter-frame is impossible. After eight consecutive skips it
    falls back to adopting the window's size so a window can never stay blank.
    Removed the earlier "surface catch-up" that resized Slint down to the stale size -
    that was the wrong direction and is what produced some of the earlier garbage.
    VERIFIED: 9 mismatched draws skipped in a double crossing, app alive, no quarter
    frames in the log.

42. Owner's second screenshot: same half-size layout at rest. Log showed the shell in
    a 3157-frame skip loop: `draw skipped: window 2360x1440 != laid-out 1180x720
    (scale 1)`. Two separate mistakes:
    a. the skip counter was reset at the top of draw(), so the "don't stay blank"
       fallback could never fire - the window was stuck skipping forever;
    b. "adopt the window's size" was the wrong recovery: it recomputes the logical
       size as pixels/scale, so a stale scale poisons the point size (590x360) and
       every later event inherits it.
    FIX (42): the scale is derived from the window instead of the size. When the
    window's pixel width != points x scale, the SCALE is the stale quantity, so the
    backend dispatches ScaleFactorChanged(actual_width / points) and then the resize.
    The point size is therefore never recomputed from a pixel size, and no skip or
    fallback path is needed. Added `start_layer_scale_watch`, a 200 ms timer that
    keeps the content view layer's `contentsScale` equal to the window's backing
    scale - macOS updates the window before the layer, and a layer still at the old
    scale is what lets a new-density frame land quarter-sized.
    VERIFIED: four crossings (300 -> -600 -> 300 twice) produced ZERO half/double
    layouts (`grep -c 'logical=590|logical=2360x1440'` = 0, previously 105), the
    `scale derived from window` line appears at each hand-off, and a Retina
    screenshot with the window fully on that display shows the UI filling the window.

43. Owner: "back to the standard transparent resizing issue". The log showed why the
    hold still did nothing: the draw-time scale adoption added in 42 runs before every
    frame and did not consult the drag flag, so `scale derived from window: 1 -> 2`
    fired in the middle of the drag even though the events had been parked.
    FIX: the draw-time adoption is skipped while a drag is in progress; the parked
    geometry is applied by the first frame after the drag.
    VERIFIED: launching with a simulated active drag and sweeping across the boundary
    now logs only `scale new=2` / `scale new=1` (parked) with NO `scale derived` and
    NO `resize phys=2360x1440`, i.e. the content is never re-rasterised during a drag.
    Expected on release: one adoption (scale derived/deferred apply) and the window
    becomes crisp on the display it was dropped on.

44. Owner's observation that cracks the question: dragging BenQ <-> AOC is perfect;
    BenQ <-> MacBook is the only pair that misbehaves, and the quarter-frame appears
    only WHILE the button is held and resolves on release.
    Why: the AOC and the BenQ are both 1920x1080 @1x, so the window's backing store
    never changes density there - it is the same bitmap moved sideways. The MacBook is
    1512x982 @2x, so crossing it changes the window's pixel size (1180x720 <->
    2360x1440) and the whole UI has to be rasterised again at the new density. Every
    artifact in this log comes from that single fact.
    The hold added in 37-43 was itself producing the quarter frame: it kept the
    renderer at 1x while macOS had already moved the surface to 2x, so the 1x frame
    landed in the top-left quarter of a 2x surface. That is why it appeared only while
    the button was held and cleared on release.
    ACTION: the hold is removed entirely (parking, deferred apply, drag flag, the
    button-polling thread and its backend API). What remains is the set of frame-level
    fixes: the scale is derived from the window when the two disagree, the logical size
    is always pixels/scale of that derived scale, and a 200 ms timer keeps the content
    layer's contentsScale equal to the window's backing scale.
    VERIFIED: four crossings, zero half/double layouts, no panics, and a Retina capture
    with the window filling its frame.
    What is left is inherent: one re-rasterisation at the boundary, because the UI is
    rasterised in this process. The reference does not pay it because its content is
    rendered out of process (WKWebView).

45. Reproduced the previous build with its window moving in AppKit's tracking
    mode. Holding the replacement frame across a backing-scale change exposed
    the compositing error in both directions. The view stayed 1180 × 720 points.
    At 2×, the previous 1180 × 720 drawable covered a quarter of the window.
    At 1×, the previous 2360 × 1440 drawable was cropped. Replaying the captured
    frames offscreen with Core Animation's top-left gravity matched the two
    broken captures to within 2 intensity levels per RGB channel on average.

    The macOS backend now samples the view bounds and the window backing scale
    together before drawing and when receiving scale or resize events. A backing
    change wakes the display link during tracking. The Metal layer fits the
    last frame to its bounds while the new drawable is pending. The app no
    longer polls and rewrites the view layer's scale or retries after release.

    In the same offscreen replay, fitting the previous frame preserved the full
    layout at both densities. On the 1× to 2× transition, opaque coverage rose
    from 24.9% to 99.9%. The native and canonical tests and the packaged app's
    headless self-check passed. A held title-bar drag on the corrected bundle
    across the physical displays remains unverified.
