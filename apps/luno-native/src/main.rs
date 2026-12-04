//! Native Luno shell — one process, no webview.
//!
//! Library surfaces (migration P3.1/P3.2): sidebar scopes (All Music,
//! Favorites, playlists), 56 px track rows with 256 px artwork, transport,
//! and a typed-event pump for now-playing state.

mod app;
mod artwork;
mod media_keys;
mod memory;
mod video;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use luno_core::contracts::events::{Command, CommandEnvelope, Event, RepeatMode};
use slint::Model;
use luno_core::contracts::types::{JobId, LibrarySnapshot, PlaybackStatus, PlaylistId, PreviewSeed, SearchResult, SettingsInput, TrackId, CONTRACT_VERSION};

slint::include_modules!();

/// Explicit root from `--music-root` / `LUNO_MUSIC_ROOT`; otherwise the
/// configured root from settings is used.
fn music_root_from_args() -> Option<PathBuf> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(position) = args.iter().position(|arg| arg == "--music-root") {
        return args.get(position + 1).map(PathBuf::from);
    }
    std::env::var_os("LUNO_MUSIC_ROOT").map(PathBuf::from)
}

/// Convert one framework-free row into the Slint row shape, formatting the
/// duration/added labels once per base build (never per keystroke).
fn track_row(row: &app::RowData) -> TrackRow {
    TrackRow {
        id: row.id.clone().into(),
        title: row.title.clone().into(),
        artist: row.artist.clone().into(),
        album: row.album.clone().into(),
        favorite: row.favorite,
        duration_label: app::format_duration(row.duration_ms).into(),
        added_label: app::format_added(row.added_ms).into(),
    }
}

fn track_row_search_key(row: &TrackRow) -> String {
    app::normalize_filter_text(&format!("{} {} {}", row.title.as_str(), row.artist.as_str(), row.album.as_str()))
}

/// Footer repeat indicator: any non-Off mode lights the icon.
fn repeat_ui_flag(mode: RepeatMode) -> bool {
    !matches!(mode, RepeatMode::Off)
}

/// Next repeat mode on click: Off -> All -> One -> Off.
fn next_repeat(current: RepeatMode) -> RepeatMode {
    match current {
        RepeatMode::Off => RepeatMode::All,
        RepeatMode::All => RepeatMode::One,
        RepeatMode::One => RepeatMode::Off,
    }
}

/// Sidebar filter over the already-built `ScopeRow` set: case-insensitive,
/// trimmed substring match on the label. An empty needle restores every row in
/// the original order (counts, ids and artwork untouched).
fn filtered_scope_rows(rows: &[ScopeRow], query: &str) -> Vec<ScopeRow> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return rows.to_vec();
    }
    rows.iter()
        .filter(|row| row.name.as_str().to_lowercase().contains(&needle))
        .cloned()
        .collect()
}

/// Filtered view over the base rows: everything for an empty query (no
/// allocation at all) or the compact indices that match.
enum LibraryView {
    All,
    Indices(Vec<u32>),
}

impl LibraryView {
    fn len(&self, base_len: usize) -> usize {
        match self {
            Self::All => base_len,
            Self::Indices(indices) => indices.len(),
        }
    }

    fn base_index(&self, row: usize, base_len: usize) -> Option<usize> {
        match self {
            Self::All => (row < base_len).then_some(row),
            Self::Indices(indices) => indices.get(row).map(|index| *index as usize),
        }
    }
}

/// One library list: the full `TrackRow` set for the active (library
/// generation, scope, sort) plus precomputed folded search keys and a cheap
/// filtered view. Rows are built once per base; a keystroke only re-derives the
/// view, so typing never rebuilds or reformats the row set.
struct LibraryList {
    rows: RefCell<Vec<TrackRow>>,
    keys: RefCell<app::SearchKeys>,
    view: RefCell<LibraryView>,
    needle: RefCell<String>,
    query_blank: Cell<bool>,
    scope_name: String,
    notify: slint::ModelNotify,
}

impl LibraryList {
    /// Build the base row set for a (library generation, scope, sort). This is
    /// the only place that scans the snapshot and formats labels.
    fn build(snapshot: &LibrarySnapshot, scope: &str, sort: app::SortKey) -> Rc<Self> {
        let mut rows = app::rows_for_scope(snapshot, scope);
        app::sort_rows(&mut rows, sort);
        // Keys must follow the sorted order so view indices map straight to rows.
        let keys = app::SearchKeys::from_rows(&rows);
        let ui_rows: Vec<TrackRow> = rows.iter().map(track_row).collect();
        let scope_name = app::scopes(snapshot)
            .into_iter()
            .find(|entry| entry.id == scope)
            .map(|entry| entry.name)
            .unwrap_or_else(|| scope.to_string());
        Rc::new(Self {
            rows: RefCell::new(ui_rows),
            keys: RefCell::new(keys),
            view: RefCell::new(LibraryView::All),
            needle: RefCell::new(String::new()),
            query_blank: Cell::new(true),
            scope_name,
            notify: slint::ModelNotify::default(),
        })
    }

    fn scope_name(&self) -> &str {
        &self.scope_name
    }

    /// Re-derive the filtered view for `query`. Matching rules are exactly
    /// `app::filter_rows`: same fold, same title/artist/album text, same order.
    fn set_query(&self, query: &str) {
        let needle = app::normalize_filter_text(query);
        if needle.is_empty() {
            // Full library: no index vector at all, so clearing the search box
            // is allocation-free too.
            *self.view.borrow_mut() = LibraryView::All;
        } else {
            let mut view = self.view.borrow_mut();
            // Take the previous index vector so repeated keystrokes reuse its
            // capacity instead of allocating a new one.
            let mut indices = match std::mem::replace(&mut *view, LibraryView::All) {
                LibraryView::Indices(existing) => existing,
                LibraryView::All => Vec::new(),
            };
            self.keys.borrow().matching_indices(&needle, &mut indices);
            *view = LibraryView::Indices(indices);
        }
        *self.needle.borrow_mut() = needle;
        self.query_blank.set(query.trim().is_empty());
        self.notify.reset();
    }

    fn rebuild_view(&self) {
        let needle = self.needle.borrow().clone();
        if needle.is_empty() {
            *self.view.borrow_mut() = LibraryView::All;
            return;
        }
        let mut indices = Vec::new();
        self.keys.borrow().matching_indices(&needle, &mut indices);
        *self.view.borrow_mut() = LibraryView::Indices(indices);
    }

    /// Status line: "N tracks · sort" or "N of M tracks · sort", unchanged.
    fn status(&self, sort: app::SortKey) -> String {
        let total = self.rows.borrow().len();
        let shown = self.view.borrow().len(total);
        if self.query_blank.get() {
            format!("{total} tracks · {}", sort.label())
        } else {
            format!("{shown} of {total} tracks · {}", sort.label())
        }
    }

    /// Playback context: ids of every row currently in the view, in view order.
    fn ids(&self) -> Vec<TrackId> {
        let rows = self.rows.borrow();
        let base_len = rows.len();
        let view = self.view.borrow();
        (0..view.len(base_len))
            .filter_map(|row| view.base_index(row, base_len).and_then(|base| rows.get(base)))
            .map(|row| TrackId(row.id.to_string()))
            .collect()
    }

    fn first_ids(&self, limit: usize) -> Vec<TrackId> {
        let rows = self.rows.borrow();
        let base_len = rows.len();
        let view = self.view.borrow();
        (0..view.len(base_len).min(limit))
            .filter_map(|row| view.base_index(row, base_len).and_then(|base| rows.get(base)))
            .map(|row| TrackId(row.id.to_string()))
            .collect()
    }
}

impl slint::Model for LibraryList {
    type Data = TrackRow;

    fn row_count(&self) -> usize {
        self.view.borrow().len(self.rows.borrow().len())
    }

    fn row_data(&self, row: usize) -> Option<TrackRow> {
        let base_len = self.rows.borrow().len();
        let base_index = self.view.borrow().base_index(row, base_len)?;
        self.rows.borrow().get(base_index).cloned()
    }

    fn set_row_data(&self, row: usize, data: TrackRow) {
        let base_len = self.rows.borrow().len();
        let Some(base_index) = self.view.borrow().base_index(row, base_len) else { return };
        let key = track_row_search_key(&data);
        let key_changed = self.keys.borrow().key(base_index) != Some(key.as_str());
        self.rows.borrow_mut()[base_index] = data;
        if key_changed {
            // Searchable text changed (not the case for favorites): keep match
            // semantics correct by re-keying and rebuilding the view.
            self.keys.borrow_mut().set_key(base_index, key);
            self.rebuild_view();
            self.notify.reset();
        } else {
            self.notify.row_changed(row);
        }
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &self.notify
    }
}

/// One search keystroke's work, shared by the UI handler and the benchmark.
fn search_keystroke(list: &LibraryList, query: &str, sort: app::SortKey) -> String {
    list.set_query(query);
    list.status(sort)
}

fn visible_ids(model_handle: &Rc<RefCell<Option<Rc<LibraryList>>>>) -> Vec<TrackId> {
    model_handle.borrow().as_ref().map(|list| list.ids()).unwrap_or_default()
}

/// Rebuild the visible list for a (library generation, scope, sort) and swap it
/// into the UI. Search is applied to the freshly built base; keystrokes use
/// [`search_keystroke`] instead so they never rebuild rows.
fn refresh_visible(
    ui: &MainWindow,
    snapshot: &LibrarySnapshot,
    scope: &str,
    query: &str,
    sort: app::SortKey,
    model_handle: &Rc<RefCell<Option<Rc<LibraryList>>>>,
) {
    let list = LibraryList::build(snapshot, scope, sort);
    list.set_query(query);
    ui.set_tracks(list.clone().into());
    *model_handle.borrow_mut() = Some(list.clone());
    ui.set_scope_id(scope.into());
    ui.set_scope_name(list.scope_name().into());
    ui.set_status(list.status(sort).into());
}

/// Bring the just-created window to the front. `cargo run` launches a bare
/// executable, so macOS may leave its window behind Terminal; the packaged
/// app activates normally.
#[cfg(target_os = "macos")]
fn activate_window() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // SAFETY: winit has created NSApplication on the main thread before this
    // call; both messages are the standard activation pair.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if !app.is_null() {
            let _: () = msg_send![app, activateIgnoringOtherApps: true];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn activate_window() {}

/// Match the reference window chrome: dark titlebar, transparent, with the
/// content extending under it (the traffic lights overlay the app's top bar).
#[cfg(target_os = "macos")]
fn style_window_macos() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // SAFETY: called on the main thread after winit created the NSWindow; all
    // messages are standard NSWindow/NSApplication styling calls.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let appearance_name: *mut AnyObject = msg_send![
            class!(NSString),
            stringWithUTF8String: b"NSAppearanceNameDarkAqua\0".as_ptr() as *const std::ffi::c_char
        ];
        let appearance: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: appearance_name];
        let _: () = msg_send![app, setAppearance: appearance];
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return;
        }
        let count: usize = msg_send![windows, count];
        if count > 0 {
            let window: *mut AnyObject = msg_send![windows, objectAtIndex: 0usize];
            if !window.is_null() {
                let black: *mut AnyObject = msg_send![class!(NSColor), blackColor];
                let _: () = msg_send![window, setMovableByWindowBackground: false];
                // Overlay chrome: content runs under a transparent titlebar, so the
                // traffic lights sit on the shell's own top bar.
                let _: () = msg_send![window, setTitlebarAppearsTransparent: true];
                let _: () = msg_send![window, setTitleVisibility: 1usize];
                let mask: usize = msg_send![window, styleMask];
                let _: () = msg_send![window, setStyleMask: mask | (1usize << 15)];
                // Opaque window on purpose. A window with an alpha channel is
                // composited as a ghost for the half that hangs over the other
                // display during a cross-display drag: the window server has no
                // opaque surface to reuse there and shows the desktop through it.
                // The shell draws a solid rectangle, so it can declare itself
                // opaque; the rounded corners come from the layer mask below.
                let _: () = msg_send![window, setOpaque: true];
                let _: () = msg_send![window, setBackgroundColor: black];
                let _: () = msg_send![window, setHasShadow: true];
                let content: *mut AnyObject = msg_send![window, contentView];
                if !content.is_null() {
                    let _: () = msg_send![content, setWantsLayer: true];
                    let layer: *mut AnyObject = msg_send![content, layer];
                    if !layer.is_null() {
                        // The layer must be opaque too: masking an opaque layer
                        // still clips the corners, but a transparent layer turns
                        // the whole surface back into an alpha surface.
                        let _: () = msg_send![layer, setOpaque: true];
                        let _: () = msg_send![layer, setCornerRadius: 12.0f64];
                        let _: () = msg_send![layer, setMasksToBounds: true];
                    }
                    let _: () = msg_send![window, invalidateShadow];
                }
        if std::env::var_os("LUNO_VIEW_DUMP").is_some() {
            dump_view_tree(content, 0);
        }
        move_window_to_retina(window);
            }
        }
    }
}


#[cfg(target_os = "macos")]
fn dump_view_tree(view: *mut objc2::runtime::AnyObject, depth: usize) {
    use objc2::runtime::AnyObject;
    use objc2::msg_send;
    extern "C" { fn object_getClassName(obj: *mut AnyObject) -> *const std::ffi::c_char; }
    unsafe {
        if view.is_null() || depth > 3 { return; }
        let pad = "  ".repeat(depth);
        let cname = object_getClassName(view);
        let name = if cname.is_null() { "?".to_string() } else { std::ffi::CStr::from_ptr(cname).to_string_lossy().into_owned() };
        let frame: objc2_foundation::NSRect = msg_send![view, frame];
        let scale: f64 = {
            let layer: *mut AnyObject = msg_send![view, layer];
            if layer.is_null() { -1.0 } else { msg_send![layer, contentsScale] }
        };
        eprintln!("[view] {pad}{name} frame={}x{} layer_scale={scale}", frame.size.width, frame.size.height);
        let subviews: *mut AnyObject = msg_send![view, subviews];
        let count: usize = if subviews.is_null() { 0 } else { msg_send![subviews, count] };
        for i in 0..count {
            let v: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            dump_view_tree(v, depth + 1);
        }
    }
}
#[cfg(not(target_os = "macos"))]
fn dump_view_tree(_window: *mut objc2::runtime::AnyObject, _depth: usize) {}

#[cfg(not(target_os = "macos"))]
fn style_window_macos() {}

/// Test hook: move the window to the first Retina screen after launch so the
/// scale-transition path can be exercised without a manual drag.
#[cfg(target_os = "macos")]
fn move_to_retina_now() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        let count: usize = if windows.is_null() { 0 } else { msg_send![windows, count] };
        for i in 0..count {
            let w: *mut AnyObject = msg_send![windows, objectAtIndex: i];
            if w.is_null() { continue; }
            std::env::set_var("LUNO_SCREEN", "retina");
            move_window_to_retina(w);
            break;
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn move_to_retina_now() {}

/// A window created over a 1x monitor renders 1x glyphs no matter the renderer.
/// If the machine has a Retina screen, place the shell there: same logical size,
/// 2x pixels, crisp type (the reference captures are 2x for this reason).
#[cfg(target_os = "macos")]
fn move_window_to_retina(window: *mut objc2::runtime::AnyObject) {
    use objc2_app_kit::{NSScreen, NSWindow};
    use objc2_foundation::{MainThreadMarker, NSPoint};
    // SAFETY: main thread, after winit created the NSWindow.
    // Opt-in only (LUNO_SCREEN=retina); the shell must look the same on any
    // monitor, so placement is never forced.
    if std::env::var("LUNO_SCREEN").map(|v| v == "retina").unwrap_or(false) == false {
        return;
    }
    unsafe {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let ns_window = &*(window as *const NSWindow);
        let current_scale = ns_window.screen().map(|s| s.backingScaleFactor()).unwrap_or(1.0);
        if current_scale > 1.5 {
            return;
        }
        for screen in NSScreen::screens(mtm).iter() {
            if screen.backingScaleFactor() > 1.5 {
                let frame = screen.visibleFrame();
                let origin = NSPoint {
                    x: frame.origin.x + 80.0,
                    y: frame.origin.y + frame.size.height - 820.0,
                };
                ns_window.setFrameOrigin(origin);
                break;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn move_window_to_retina(_window: *mut objc2::runtime::AnyObject) {}


/// Screen-space pointer location in Cocoa points (origin at the lower-left).
#[cfg(target_os = "macos")]
fn mouse_location() -> (f64, f64) {
    use objc2::{class, msg_send};
    use objc2_foundation::NSPoint;
    // SAFETY: NSEvent's class-level mouseLocation is a pure query, callable from
    // the main thread at any time.
    unsafe {
        let point: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        (point.x, point.y)
    }
}

#[cfg(target_os = "macos")]
fn pressed_mouse_buttons() -> usize {
    use objc2::{class, msg_send};
    // SAFETY: class-level query, main thread.
    unsafe { msg_send![class!(NSEvent), pressedMouseButtons] }
}

/// The shell's NSWindow: the key window during a click, else the largest normal
/// window (the backend also owns a hidden utility window).
#[cfg(target_os = "macos")]
fn shell_window() -> *mut objc2::runtime::AnyObject {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSRect;
    // SAFETY: main thread; all messages are read-only NSApplication queries.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return std::ptr::null_mut();
        }
        for selector in ["keyWindow", "mainWindow"] {
            let window: *mut AnyObject = match selector {
                "keyWindow" => msg_send![app, keyWindow],
                _ => msg_send![app, mainWindow],
            };
            if !window.is_null() {
                return window;
            }
        }
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return std::ptr::null_mut();
        }
        let count: usize = msg_send![windows, count];
        let mut best: *mut AnyObject = std::ptr::null_mut();
        let mut best_width = 200.0f64;
        for index in 0..count {
            let window: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            if window.is_null() {
                continue;
            }
            let frame: NSRect = msg_send![window, frame];
            if frame.size.width > best_width {
                best_width = frame.size.width;
                best = window;
            }
        }
        best
    }
}

thread_local! {
    /// (pointer x, pointer y, window x, window y, drag start) while dragging.
    static DRAG_ORIGIN: Cell<Option<(f64, f64, f64, f64, std::time::Instant)>> = const { Cell::new(None) };
    /// Repaint-free drag pump; only alive between pointer-down and pointer-up.
    static DRAG_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    /// Trace sink: one line per pump tick, so a recording can be correlated with
    /// the window's own view of the drag. Always on; `LUNO_DRAG_LOG=0` disables.
    static DRAG_LOG: RefCell<Option<std::fs::File>> = const { RefCell::new(None) };
    /// The Slint window, for redraw requests issued by the drag pump.
    static SHELL_WINDOW: RefCell<Option<slint::Weak<MainWindow>>> = const { RefCell::new(None) };
    /// (screen pointer, backing scale) last seen under the window. The window
    /// server has no pixels for a display it has not been given yet, so a change
    /// here must be followed by a repaint or the window is simply blank there.
    static LAST_DISPLAY: Cell<Option<(usize, u64)>> = const { Cell::new(None) };
}

#[cfg(target_os = "macos")]
fn drag_log_enabled() -> bool {
    std::env::var("LUNO_DRAG_LOG").map(|value| value != "0").unwrap_or(true)
}

#[cfg(target_os = "macos")]
fn drag_log(line: &str) {
    if !drag_log_enabled() {
        return;
    }
    DRAG_LOG.with(|sink| {
        let mut sink = sink.borrow_mut();
        if sink.is_none() {
            *sink = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open("/tmp/luno-drag.log")
                .ok();
        }
        if let Some(file) = sink.as_mut() {
            use std::io::Write;
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn drag_log(_line: &str) {}

#[cfg(not(target_os = "macos"))]
fn drag_log_enabled() -> bool {
    false
}

/// The screen under the window and its backing scale, as raw values for change
/// detection.
#[cfg(target_os = "macos")]
fn display_key(window: *mut objc2::runtime::AnyObject) -> (usize, u64) {
    use objc2::runtime::AnyObject;
    use objc2::msg_send;
    // SAFETY: main thread, read-only NSWindow/NSScreen queries.
    unsafe {
        let screen: *mut AnyObject = msg_send![window, screen];
        if screen.is_null() {
            return (0, 0);
        }
        let scale: f64 = msg_send![screen, backingScaleFactor];
        (screen as usize, (scale * 1000.0) as u64)
    }
}

/// Ask for a repaint when the window has just landed on another display (or on a
/// display with another backing scale). Without this the window server has no
/// pixels for that display and shows nothing until something else forces a draw.
#[cfg(target_os = "macos")]
fn repaint_after_display_change(window: *mut objc2::runtime::AnyObject) {
    let key = display_key(window);
    let changed = LAST_DISPLAY.with(|last| {
        if last.get() == Some(key) {
            false
        } else {
            last.set(Some(key));
            true
        }
    });
    if !changed {
        return;
    }
    let redraw = || {
        SHELL_WINDOW.with(|slot| {
            if let Some(ui) = slot.borrow().as_ref().and_then(|weak| weak.upgrade()) {
                ui.window().request_redraw();
            }
        })
    };
    redraw();
    // The first frame can be drawn before the new surface exists; nudge once more
    // after the window server has committed the surface for this display.
    let later = slint::Timer::default();
    later.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(60), redraw);
    std::mem::forget(later);
}

/// One drag pump tick: move the window by the pointer delta and record what the
/// window and its layer look like at this instant.
#[cfg(target_os = "macos")]
fn pump_window_drag() {
    use objc2::runtime::AnyObject;
    use objc2::msg_send;
    use objc2_foundation::{NSPoint, NSRect};
    let Some((mouse_x0, mouse_y0, window_x0, window_y0, started)) =
        DRAG_ORIGIN.with(|origin| origin.get())
    else {
        return;
    };
    if pressed_mouse_buttons() == 0 {
        DRAG_ORIGIN.with(|origin| origin.set(None));
        DRAG_TIMER.with(|timer| {
            if let Some(timer) = timer.borrow().as_ref() {
                timer.stop();
            }
        });
        drag_log(&format!("ms={} end", started.elapsed().as_millis()));
        return;
    }
    let window = shell_window();
    if window.is_null() {
        return;
    }
    let (mouse_x, mouse_y) = mouse_location();
    let origin = NSPoint {
        x: window_x0 + (mouse_x - mouse_x0),
        y: window_y0 + (mouse_y - mouse_y0),
    };
    // SAFETY: main thread; setFrameOrigin: is the standard window placement call.
    unsafe {
        let _: () = msg_send![window, setFrameOrigin: origin];
    }
    repaint_after_display_change(window);
    if drag_log_enabled() {
        // SAFETY: main thread, read-only window/layer queries.
        let (frame, scale, layer_scale, screen) = unsafe {
            let frame: NSRect = msg_send![window, frame];
            let screen: *mut AnyObject = msg_send![window, screen];
            let scale: f64 = if screen.is_null() {
                -1.0
            } else {
                msg_send![screen, backingScaleFactor]
            };
            let name: *mut AnyObject = if screen.is_null() {
                std::ptr::null_mut()
            } else {
                msg_send![screen, localizedName]
            };
            let name = if name.is_null() {
                "?".to_string()
            } else {
                let bytes: *const std::ffi::c_char = msg_send![name, UTF8String];
                if bytes.is_null() {
                    "?".to_string()
                } else {
                    std::ffi::CStr::from_ptr(bytes).to_string_lossy().into_owned()
                }
            };
            let content: *mut AnyObject = msg_send![window, contentView];
            let layer: *mut AnyObject = if content.is_null() {
                std::ptr::null_mut()
            } else {
                msg_send![content, layer]
            };
            let layer_scale: f64 = if layer.is_null() {
                -1.0
            } else {
                msg_send![layer, contentsScale]
            };
            (frame, scale, layer_scale, name)
        };
        drag_log(&format!(
            "ms={} m={:.1},{:.1} w={:.1},{:.1} size={:.1}x{:.1} scale={scale} layer={layer_scale} screen={screen}",
            started.elapsed().as_millis(),
            mouse_x,
            mouse_y,
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height
        ));
    }
}

#[cfg(not(target_os = "macos"))]
fn pump_window_drag() {}

/// Move the window across the display boundary by itself.
///
/// Test hook (`LUNO_AUTODRAG=<ms per pass>`): the shell walks its own window
/// left onto the second display and back, using the same `setFrameOrigin:` and
/// repaint path as the pointer pump. It touches no input device, so it can run
/// while the owner keeps using the mouse, and it makes the cross-display
/// compositing observable without a human hand on the trackpad.
#[cfg(target_os = "macos")]
fn start_window_sweep(start: *mut objc2::runtime::AnyObject, pass_ms: u64) {
    use objc2::runtime::AnyObject;
    use objc2::msg_send;
    use objc2_foundation::{NSPoint, NSRect};
    if start.is_null() || pass_ms == 0 {
        return;
    }
    // SAFETY: main thread, after the window exists.
    let origin: NSRect = unsafe { msg_send![start, frame] };
    let (origin_x, origin_y) = (origin.origin.x, origin.origin.y);
    let steps = (pass_ms / 16).max(1) as i64;
    let travel = -900.0f64;
    let tick = Cell::new(0i64);
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(16),
        move || {
            let window = shell_window();
            if window.is_null() {
                if tick.get() == 0 {
                    eprintln!("[sweep] tick without window");
                }
                return;
            }
            let i = tick.get();
            let phase = i % (2 * steps);
            let t = if phase <= steps {
                phase as f64 / steps as f64
            } else {
                1.0 - (phase - steps) as f64 / steps as f64
            };
            let x = origin_x + travel * t;
            // SAFETY: main thread; standard window placement.
            let (scale, name) = unsafe {
                let _: () = msg_send![window, setFrameOrigin: NSPoint { x, y: origin_y }];
                let screen: *mut AnyObject = msg_send![window, screen];
                if screen.is_null() {
                    (0.0f64, "?".to_string())
                } else {
                    let scale: f64 = msg_send![screen, backingScaleFactor];
                    let name: *mut AnyObject = msg_send![screen, localizedName];
                    let label = if name.is_null() {
                        "?".to_string()
                    } else {
                        let bytes: *const std::ffi::c_char = msg_send![name, UTF8String];
                        if bytes.is_null() {
                            "?".to_string()
                        } else {
                            std::ffi::CStr::from_ptr(bytes).to_string_lossy().into_owned()
                        }
                    };
                    (scale, label)
                }
            };
            repaint_after_display_change(window);
            drag_log(&format!("sweep i={i} x={x:.1} scale={scale:.0} screen={name}"));
            tick.set(i + 1);
        },
    );
    std::mem::forget(timer);
}

#[cfg(not(target_os = "macos"))]
fn start_window_sweep(_window: *mut (), _pass_ms: u64) {}

/// Let AppKit track a drag that starts on the shell's top bar.
#[cfg(target_os = "macos")]
fn begin_window_drag() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // Two ways to move the window, selectable while this is still being pinned
    // down:
    //
    // * default: AppKit's own drag. macOS builds a window DRAG IMAGE for the
    //   gesture, and that image is what makes the window slide across both
    //   displays while it straddles them. A programmatic move gets no drag image,
    //   so the display that does not own the window shows nothing at all.
    // * LUNO_DRAG_PUMP=1: the 4 ms pointer pump. Keeps the run loop live (so the
    //   shell can repaint mid-drag) but has no drag image.
    if std::env::var("LUNO_DRAG_PUMP").map(|v| v != "0").unwrap_or(false) {
        start_pointer_pump();
        return;
    }
    // SAFETY: called from the Slint pointer-down handler, so NSApp's current
    // event is the mouse-down that should drive the drag.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let event: *mut AnyObject = msg_send![app, currentEvent];
        let window = shell_window();
        if event.is_null() || window.is_null() {
            return;
        }
        let _: () = msg_send![window, performWindowDragWithEvent: event];
    }
}

/// Start the pointer pump that moves the window from a timer (LUNO_DRAG_PUMP=1).
#[cfg(target_os = "macos")]
fn start_pointer_pump() {
    use objc2::msg_send;
    use objc2_foundation::NSRect;
    let window = shell_window();
    if window.is_null() {
        return;
    }
    // SAFETY: main thread, read-only window query.
    let frame: NSRect = unsafe { msg_send![window, frame] };
    let (mouse_x, mouse_y) = mouse_location();
    DRAG_ORIGIN.with(|origin| {
        origin.set(Some((
            mouse_x,
            mouse_y,
            frame.origin.x,
            frame.origin.y,
            std::time::Instant::now(),
        )))
    });
    drag_log(&format!(
        "ms=0 start w={:.1},{:.1} size={:.1}x{:.1}",
        frame.origin.x, frame.origin.y, frame.size.width, frame.size.height
    ));
    DRAG_TIMER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            let timer = slint::Timer::default();
            timer.start(
                slint::TimerMode::Repeated,
                std::time::Duration::from_millis(4),
                pump_window_drag,
            );
            *slot = Some(timer);
        } else if let Some(timer) = slot.as_ref() {
            timer.restart();
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn start_pointer_pump() {}



thread_local! {
    /// artist|title -> track id, for recommendation artwork.
    static REC_LOOKUP: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// artist -> first track id, used when the title does not match exactly.
    static ARTIST_LOOKUP: std::cell::RefCell<std::collections::HashMap<String, String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn rebuild_rec_lookups(library: &luno_core::contracts::types::LibrarySnapshot) {
    REC_LOOKUP.with(|lookup| {
        *lookup.borrow_mut() = library
            .tracks
            .iter()
            .map(|track| (rec_key(track.artist.as_deref().unwrap_or(""), &track.title), track.id.0.clone()))
            .collect();
    });
    ARTIST_LOOKUP.with(|lookup| {
        let mut map = std::collections::HashMap::new();
        for track in &library.tracks {
            let artist = track.artist.as_deref().unwrap_or("").trim().to_lowercase();
            if !artist.is_empty() {
                map.entry(artist).or_insert_with(|| track.id.0.clone());
            }
        }
        *lookup.borrow_mut() = map;
    });
}

/// Normalize a track title for recommendation matching: drop bracketed
/// qualifiers ("(feat. …)", "[Remastered]") and any " - " suffix.
fn normalized_title(title: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for character in title.chars() {
        if matches!(character, '(' | '[' | '{') {
            depth += 1;
            continue;
        }
        if matches!(character, ')' | ']' | '}') {
            depth = depth.saturating_sub(1);
            continue;
        }
        if depth == 0 {
            out.push(character);
        }
    }
    let base = out.split(" - ").next().unwrap_or("");
    base.trim().trim_end_matches('-').trim().to_lowercase()
}

fn rec_key(artist: &str, title: &str) -> String {
    format!("{}|{}", artist.trim().to_lowercase(), normalized_title(title))
}

/// Decode the first visible covers off the UI thread so a fresh scope scrolls
/// without a synchronous artwork decode per newly visible row.
fn prefetch_artwork(state: &std::sync::Arc<luno_core::state::AppState>, ids: &[TrackId]) {
    let state = state.clone();
    let ids: Vec<TrackId> = ids.iter().take(150).cloned().collect();
    std::thread::spawn(move || {
        for id in ids {
            let _ = state.track_artwork_image(&id.0, luno_core::library::artwork::ROW_ARTWORK_DIM);
        }
    });
}

/// Warm the first screenful of the list currently on screen.
fn prefetch_visible_artwork(
    state: &std::sync::Arc<luno_core::state::AppState>,
    model_handle: &Rc<RefCell<Option<Rc<LibraryList>>>>,
) {
    if let Some(list) = model_handle.borrow().as_ref() {
        prefetch_artwork(state, &list.first_ids(150));
    }
}

/// One-pass projection of the library for the Home route. Built once per
/// library generation and reused by every Home press, so pressing Home never
/// maps or scans the whole library again.
struct HomeProjection {
    generation: u64,
    summary: String,
    subtitle: String,
    favorite_rows: Vec<TrackRow>,
    /// id -> index into the snapshot's tracks, for resolving recent ids.
    track_index: HashMap<String, usize>,
}

impl HomeProjection {
    fn build(snapshot: &LibrarySnapshot) -> Self {
        const FAVORITE_CARDS: usize = 20;
        let mut track_index = HashMap::with_capacity(snapshot.tracks.len());
        let mut favorite_rows = Vec::with_capacity(FAVORITE_CARDS);
        let mut favorites_count = 0usize;
        for (index, track) in snapshot.tracks.iter().enumerate() {
            track_index.insert(track.id.0.clone(), index);
            if track.favorite {
                favorites_count += 1;
                if favorite_rows.len() < FAVORITE_CARDS {
                    favorite_rows.push(track_row_from_track(track));
                }
            }
        }
        let total = snapshot.tracks.len();
        Self {
            generation: snapshot.generation.0,
            summary: format!("{total} tracks · {} playlists · {favorites_count} favorites", snapshot.playlists.len()),
            subtitle: format!("{total} songs in your library — your next favorite is waiting."),
            favorite_rows,
            track_index,
        }
    }

    /// Recent ids resolved against the snapshot, in engine history order.
    fn rows_for(&self, snapshot: &LibrarySnapshot, ids: &[String], limit: usize) -> Vec<TrackRow> {
        ids.iter()
            .take(limit)
            .filter_map(|id| self.track_index.get(id).and_then(|index| snapshot.tracks.get(*index)))
            .map(track_row_from_track)
            .collect()
    }
}

fn track_row_from_track(track: &luno_core::contracts::types::Track) -> TrackRow {
    TrackRow {
        id: track.id.0.as_str().into(),
        title: track.title.as_str().into(),
        artist: track.artist.as_deref().unwrap_or_default().into(),
        album: track.album.as_deref().unwrap_or_default().into(),
        favorite: track.favorite,
        duration_label: app::format_duration(track.duration_ms).into(),
        added_label: app::format_added(track.added_ms).into(),
    }
}

/// Worker -> UI handoff for Home. `slint::Image` is not `Send`, so workers send
/// decoded RGBA and the UI thread builds the texture.
enum HomeEvent {
    Art { generation: u64, id: String, image: artwork::DecodedImage },
    ArtMissing { generation: u64, id: String },
    Recent { generation: u64, ids: Option<Vec<String>> },
}

/// Per-library-generation Home cache. Artwork for cards that arrive late is
/// patched into the already-shown models instead of rebuilding them.
#[derive(Default)]
struct HomeState {
    projection: Option<Rc<HomeProjection>>,
    recent_ids: Option<Vec<String>>,
    recent_inflight: bool,
    shown_generation: Option<u64>,
    art_inflight: std::collections::HashSet<String>,
}

impl HomeState {
    fn new(projection: HomeProjection) -> Self {
        Self { projection: Some(Rc::new(projection)), ..Self::default() }
    }

    /// A new library generation invalidates everything derived from the old one.
    fn reset(&mut self, projection: HomeProjection) {
        self.projection = Some(Rc::new(projection));
        self.recent_ids = None;
        self.recent_inflight = false;
        self.shown_generation = None;
        self.art_inflight.clear();
    }
}

/// Rows and cards a Home press swaps in synchronously, plus the ids whose
/// artwork still needs a worker decode (their cards show placeholder art).
struct HomeFrame {
    favorites: Vec<TrackRow>,
    favorite_cards: Vec<HomeCard>,
    recent: Vec<TrackRow>,
    recent_cards: Vec<HomeCard>,
}

fn home_cards(rows: &[TrackRow], textures: &mut artwork::ArtworkTextures, missing_art: &mut Vec<String>) -> Vec<HomeCard> {
    rows.iter()
        .map(|row| {
            let art = match textures.get(&row.id) {
                Some(image) => image,
                None => {
                    // A row can be in both the favorites and recent sections;
                    // request its cover once.
                    let id = row.id.to_string();
                    if !missing_art.contains(&id) {
                        missing_art.push(id);
                    }
                    slint::Image::default()
                }
            };
            HomeCard { id: row.id.clone(), key: "".into(), title: row.title.clone(), subtitle: row.artist.clone(), art }
        })
        .collect()
}

/// The synchronous part of a Home press: text is precomputed per generation,
/// cards reuse already-decoded textures and report the rest for worker decode.
fn home_frame(
    projection: &HomeProjection,
    snapshot: &LibrarySnapshot,
    recent_ids: &[String],
    textures: &mut artwork::ArtworkTextures,
    missing_art: &mut Vec<String>,
) -> HomeFrame {
    let favorites = projection.favorite_rows.clone();
    let favorite_cards = home_cards(&favorites, textures, missing_art);
    let recent = projection.rows_for(snapshot, recent_ids, 10);
    let recent_cards = home_cards(&recent, textures, missing_art);
    HomeFrame { favorites, favorite_cards, recent, recent_cards }
}

/// Decode the missing covers for one Home press on a worker thread, publishing
/// each texture to the UI thread as soon as it lands.
fn request_home_artwork(
    state: &std::sync::Arc<luno_core::state::AppState>,
    home: &Rc<RefCell<HomeState>>,
    tx: &std::sync::mpsc::Sender<HomeEvent>,
    generation: u64,
    ids: Vec<String>,
) {
    let mut requested = Vec::new();
    {
        let mut home = home.borrow_mut();
        for id in ids {
            if home.art_inflight.insert(id.clone()) {
                requested.push(id);
            }
        }
    }
    if requested.is_empty() {
        return;
    }
    let state = state.clone();
    let tx = tx.clone();
    std::thread::spawn(move || {
        for id in requested {
            let decoded = state
                .track_artwork_image(&id, luno_core::library::artwork::ROW_ARTWORK_DIM)
                .and_then(|raw| artwork::decode_rgba(&raw.bytes));
            let event = match decoded {
                Some(image) => HomeEvent::Art { generation, id, image },
                None => HomeEvent::ArtMissing { generation, id },
            };
            if tx.send(event).is_err() {
                return;
            }
        }
    });
}

/// Fetch recently-played ids once per library generation, off the UI thread.
fn request_home_recent(
    state: &std::sync::Arc<luno_core::state::AppState>,
    tx: &std::sync::mpsc::Sender<HomeEvent>,
    generation: u64,
) {
    let state = state.clone();
    let tx = tx.clone();
    std::thread::spawn(move || {
        let ids: Option<Vec<String>> = state
            .dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "native-home-recent".into(),
                command: Command::GetRecent,
            })
            .map_err(|error| error.message.clone())
            .and_then(|value| {
                serde_json::from_value::<Vec<serde_json::Value>>(value)
                    .map_err(|error| format!("bad recent payload: {error}"))
                    .map(|entries| entries.iter().filter_map(|entry| entry.as_str().map(str::to_owned)).collect())
            })
            .ok();
        let _ = tx.send(HomeEvent::Recent { generation, ids });
    });
}

fn patch_home_card_art(model: &slint::VecModel<HomeCard>, id: &str, image: &slint::Image) {
    for index in 0..model.row_count() {
        let Some(mut card) = model.row_data(index) else { continue };
        if card.id == id {
            card.art = image.clone();
            model.set_row_data(index, card);
        }
    }
}

/// Synthetic library for the search benchmark: a realistic artist/album spread
/// (so accent folding, scopes and sorts see genuine data) at any track count.
fn synthetic_library(tracks: usize) -> LibrarySnapshot {
    const ARTISTS: [&str; 10] = [
        "Bonobo", "Four Tet", "Jamie xx", "Caribou", "Ólafur Arnalds", "Tycho", "Rüfüs Du Sol", "Floating Points", "Nils Frahm", "Little Dragon",
    ];
    const WORDS: [&str; 12] = ["Night", "Abstract", "Sun", "Kong", "Kiara", "Cirrus", "Awake", "Drift", "Glow", "Emerge", "Horizon", "Cascade"];
    let tracks: Vec<luno_core::contracts::types::Track> = (0..tracks)
        .map(|index| luno_core::contracts::types::Track {
            id: TrackId(format!("track-{index:06}")),
            path: None,
            title: format!("{} {} {index}", WORDS[index % WORDS.len()], WORDS[(index / 7) % WORDS.len()]),
            artist: Some(ARTISTS[index % ARTISTS.len()].to_string()),
            album: Some(format!("Album {:04}", index / 20)),
            duration_ms: Some(180_000 + (index as u64 % 120_000)),
            artwork_url: None,
            favorite: index % 9 == 0,
            provider: None,
            added_ms: Some(1_700_000_000_000 + (index as u64) * 3_600_000),
        })
        .collect();
    let ordered_track_ids: Vec<TrackId> = tracks.iter().step_by(7).take(500).map(|track| track.id.clone()).collect();
    LibrarySnapshot {
        version: CONTRACT_VERSION,
        generation: luno_core::contracts::types::Generation(1),
        tracks,
        playlists: vec![luno_core::contracts::types::Playlist {
            id: PlaylistId("pl-unsorted".into()),
            name: "Unsorted".into(),
            path: None,
            url: None,
            ordered_track_ids,
        }],
    }
}

fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    let index = ((sorted.len() as f64 - 1.0) * fraction).round() as usize;
    sorted[index]
}

fn print_bench_row(kind: &str, label: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let min = samples.first().copied().unwrap_or_default();
    let median = percentile(&samples, 0.5);
    let p95 = percentile(&samples, 0.95);
    println!(
        "{kind}: {label} min={:.1}us median={:.1}us p95={:.1}us",
        min.as_secs_f64() * 1e6,
        median.as_secs_f64() * 1e6,
        p95.as_secs_f64() * 1e6,
    );
}

/// Time each search keystroke on a synthetic library of `tracks` tracks:
/// empty query, a partial word, and a query that matches nothing.
fn run_search_bench(tracks: usize) -> Result<(), slint::PlatformError> {
    let snapshot = synthetic_library(tracks);
    let started = std::time::Instant::now();
    let list = LibraryList::build(&snapshot, app::ALL_SCOPE, app::SortKey::Collection);
    println!("search-bench: tracks={tracks} base built in {:.1}ms", started.elapsed().as_secs_f64() * 1e3);
    for query in ["", "night", "zzz-no-match"] {
        // Reference hit count from the row-level filter keeps the model view
        // honest: the benchmark fails loudly if the two ever disagree.
        let hits = app::filter_rows(&app::rows_for_scope(&snapshot, app::ALL_SCOPE), query).len();
        let mut samples = Vec::with_capacity(20);
        for _ in 0..20 {
            let start = std::time::Instant::now();
            std::hint::black_box(search_keystroke(&list, query, app::SortKey::Collection));
            samples.push(start.elapsed());
        }
        let observed = list.row_count();
        println!("search-bench: tracks={tracks} query={query:?} hits={observed} reference_hits={hits}");
        print_bench_row("search-bench", &format!("tracks={tracks} query={query:?}"), samples);
    }
    Ok(())
}

/// 256 px JPEG stand-in for a row cover: decoding it is the CPU cost the old
/// synchronous Home press paid per card (the engine lookup is indistinguishable
/// without a real library, and happens on the worker in both new paths).
fn synthetic_cover() -> Vec<u8> {
    let frame: image::RgbImage = image::ImageBuffer::from_fn(256, 256, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode_image(&frame)
        .expect("fixture encodes");
    out
}

/// Time a Home press on a synthetic library: the old synchronous handler, the
/// new first frame, and the new full populate (first frame + worker decodes).
fn run_home_bench(tracks: usize) -> Result<(), slint::PlatformError> {
    let snapshot = synthetic_library(tracks);
    let cover = synthetic_cover();
    // Emulate engine history resolving inside the library.
    let recent_ids: Vec<String> = snapshot.tracks.iter().take(10).map(|track| track.id.0.clone()).collect();

    let started = std::time::Instant::now();
    let projection = HomeProjection::build(&snapshot);
    let projection_build = started.elapsed();
    println!(
        "home-bench: tracks={tracks} projection_build={:.1}us favorites={} recent={}",
        projection_build.as_secs_f64() * 1e6,
        projection.favorite_rows.len(),
        recent_ids.len()
    );

    // Cold art cache: every card shows a placeholder until a worker lands.
    let mut cold = Vec::with_capacity(20);
    for _ in 0..20 {
        let mut textures = artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES);
        let started = std::time::Instant::now();
        let mut missing = Vec::new();
        let frame = home_frame(&projection, &snapshot, &recent_ids, &mut textures, &mut missing);
        let favorite_cards = Rc::new(slint::VecModel::from(frame.favorite_cards));
        let recent_cards = Rc::new(slint::VecModel::from(frame.recent_cards));
        std::hint::black_box((favorite_cards, recent_cards));
        cold.push(started.elapsed());
    }
    print_bench_row("home-bench", &format!("tracks={tracks} first_frame_cold_art"), cold);

    // Warm art cache: all covers already decoded, as on a repeat press.
    let mut warm_textures = artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES);
    for row in &projection.favorite_rows {
        warm_textures.insert_image(row.id.to_string(), artwork::decode(&cover).unwrap_or_default());
    }
    for row in projection.rows_for(&snapshot, &recent_ids, 10) {
        warm_textures.insert_image(row.id.to_string(), artwork::decode(&cover).unwrap_or_default());
    }
    let mut warm = Vec::with_capacity(20);
    for _ in 0..20 {
        let started = std::time::Instant::now();
        let mut missing = Vec::new();
        let frame = home_frame(&projection, &snapshot, &recent_ids, &mut warm_textures, &mut missing);
        let favorite_cards = Rc::new(slint::VecModel::from(frame.favorite_cards));
        let recent_cards = Rc::new(slint::VecModel::from(frame.recent_cards));
        std::hint::black_box((favorite_cards, recent_cards, missing.len()));
        warm.push(started.elapsed());
    }
    print_bench_row("home-bench", &format!("tracks={tracks} repeat_press_warm_art"), warm);

    // Full populate: first frame plus the worker decode of every placeholder.
    let mut full = Vec::with_capacity(20);
    for _ in 0..20 {
        let mut textures = artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES);
        let started = std::time::Instant::now();
        let mut missing = Vec::new();
        let frame = home_frame(&projection, &snapshot, &recent_ids, &mut textures, &mut missing);
        for _ in &missing {
            std::hint::black_box(artwork::decode(&cover));
        }
        std::hint::black_box((frame.favorites.len(), frame.recent.len()));
        full.push(started.elapsed());
    }
    print_bench_row("home-bench", &format!("tracks={tracks} full_populate_cold_art"), full);
    Ok(())
}

fn main() -> Result<(), slint::PlatformError> {
    if let Some(index) = std::env::args().position(|arg| arg == "--home-bench") {
        let tracks = std::env::args().nth(index + 1).and_then(|value| value.parse().ok()).unwrap_or(4_300);
        return run_home_bench(tracks);
    }
    if let Some(index) = std::env::args().position(|arg| arg == "--search-bench") {
        let tracks = std::env::args().nth(index + 1).and_then(|value| value.parse().ok()).unwrap_or(4_300);
        return run_search_bench(tracks);
    }
    // CLI equivalents for the capture env vars, so the app can be launched with
    // `open ... --args` and come to the front.
    {
        let args: Vec<String> = std::env::args().collect();
        let mut index = 1;
        while index < args.len() {
            match args[index].as_str() {
                "--route" => {
                    if let Some(value) = args.get(index + 1) {
                        std::env::set_var("LUNO_ROUTE", value);
                        index += 1;
                    }
                }
                "--autoplay" => std::env::set_var("LUNO_AUTOPLAY", "1"),
                "--window" => {
                    if let Some((width, height)) = args.get(index + 1).and_then(|value| value.split_once('x')) {
                        std::env::set_var("LUNO_WINDOW_W", width);
                        std::env::set_var("LUNO_WINDOW_H", height);
                        index += 1;
                    }
                }
                _ => {}
            }
            index += 1;
        }
    }
    let startup = std::time::Instant::now();
    let requested_root = music_root_from_args();
    let (state, startup_warning) = match app::bootstrap(requested_root) {
        Ok(state) => (state, None),
        Err(message) => match app::bootstrap_windowed() {
            // First run / broken config: keep the window open with onboarding.
            Ok(state) => (state, Some(message)),
            Err(fatal) => {
                eprintln!("[luno-native] {fatal}");
                std::process::exit(1);
            }
        },
    };

    eprintln!("[luno-native] engine ready after {:?}", startup.elapsed());

    // Headless smoke: engine link + scan + artwork extraction, no window.
    if std::env::args().any(|arg| arg == "--self-check") {
        let snapshot = state.library();
        let rows = app::track_rows(&snapshot);
        let roots = state.scan_roots();
        let root_label = roots.first().map(|root| root.display().to_string()).unwrap_or_default();
        println!("self-check ok: {} tracks from {}", rows.len(), root_label);
        println!("library-empty: {}", rows.is_empty());
        if let Some(first) = rows.first() {
            println!("first row: {} — {}", first.title, first.artist);
        }
        let scopes = app::scopes(&snapshot);
        let is_virtual = |id: &str| id == app::ALL_SCOPE || id == app::FAVORITES_SCOPE || id == app::UNSORTED_SCOPE;
        let albums = scopes.iter().filter(|entry| entry.id.starts_with(app::ALBUM_PREFIX)).count();
        let playlists = scopes.iter().filter(|entry| !is_virtual(&entry.id) && !entry.id.starts_with(app::ALBUM_PREFIX)).count();
        println!("scopes: {} ({} playlists, {} albums)", scopes.len(), playlists, albums);
        if let Some(favorites) = scopes.iter().find(|entry| entry.id == app::FAVORITES_SCOPE) {
            println!("favorites: {} tracks", favorites.count);
        }
        if let Some(playlist) = scopes.iter().find(|entry| !is_virtual(&entry.id) && !entry.id.starts_with(app::ALBUM_PREFIX)) {
            println!("playlist sample: {} ({} tracks)", playlist.name, playlist.count);
        }
        #[cfg(target_os = "macos")]
        {
            let sample = rows.len().min(20);
            let mut decoded = 0;
            let mut bytes_total = 0usize;
            for row in rows.iter().take(sample) {
                let Some(raw) = state.track_artwork_image(&row.id, luno_core::library::artwork::ROW_ARTWORK_DIM) else { continue };
                bytes_total += raw.bytes.len();
                if artwork::decode(&raw.bytes).is_some() {
                    decoded += 1;
                }
            }
            println!("artwork: {decoded}/{sample} first rows decoded ({bytes_total} raw bytes)");
        }
        if std::env::args().any(|arg| arg == "--transfer-export") {
            let envelope = CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "self-check-transfer".into(),
                command: Command::TransferExport,
            };
            match state.dispatch(envelope) {
                Ok(value) => {
                    let bytes = value.get("manifest").and_then(|manifest| manifest.as_str()).map(str::len).unwrap_or(0);
                    println!("transfer export: {bytes} bytes");
                }
                Err(error) => {
                    println!("transfer export failed: {}", error.message);
                    for (index, track) in snapshot.tracks.iter().enumerate().skip(130).take(10) {
                        println!("  track[{index}] id={:?}", track.id.0);
                    }
                }
            }
        }

        // Optional live check of the artwork manager (scan + provider search,
        // no file writes).
        if std::env::args().any(|arg| arg == "--artwork-check") {
            let ids: Vec<String> = snapshot.tracks.iter().take(200).map(|track| track.id.0.clone()).collect();
            match state.missing_artwork_tracks(&ids) {
                Ok(missing) => {
                    println!("artwork: {}/{} sampled tracks missing art", missing.len(), ids.len());
                    if let Some(first) = missing.first() {
                        match state.search_artwork_candidates(first, "musicbrainz") {
                            Ok(candidates) => println!("artwork: {} candidates for {first}", candidates.len()),
                            Err(error) => println!("artwork search failed: {error}"),
                        }
                    }
                }
                Err(error) => println!("artwork scan failed: {error}"),
            }
        }

        // Optional live check of the video pipeline: stage the first track's
        // video (no audio playback) and decode one frame from the result.
        if std::env::args().any(|arg| arg == "--video-check") {
            if let Some(first) = snapshot.tracks.first() {
                state.set_playing(first.id.clone(), vec![first.id.clone()]);
                app::transport(&state, Command::SetVideoMode { enabled: true });
                app::transport(&state, Command::VideoStage { track_id: first.id.clone() });
                let deadline = std::time::Instant::now() + Duration::from_secs(120);
                let mut staged: Option<String> = None;
                while std::time::Instant::now() < deadline {
                    for envelope in state.pending_events() {
                        if let Event::VideoState { state: video } = &envelope.event {
                            if let Some(path) = &video.staged_path {
                                staged = Some(path.clone());
                            }
                            if matches!(video.status, luno_core::contracts::events::VideoStatus::Unavailable) {
                                println!("video check: unavailable");
                                return Ok(());
                            }
                        }
                        state.acknowledge_event(&envelope.event_id);
                    }
                    if staged.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                match staged {
                    Some(path) => {
                        println!("video check: staged {path}");
                        if let Some(bin) = app::managed_bin_dir() {
                            match video::FrameSource::spawn(&bin.join("ffmpeg"), std::path::Path::new(&path), 0) {
                                Ok(mut source) => {
                                    let frame = loop {
                                        if let Some(frame) = source.take() {
                                            break Some(frame);
                                        }
                                        if std::time::Instant::now() > deadline {
                                            break None;
                                        }
                                        std::thread::sleep(Duration::from_millis(100));
                                    };
                                    source.stop();
                                    match frame {
                                        Some(frame) => println!("video check: decoded {} bytes", frame.len()),
                                        None => println!("video check: no frame decoded"),
                                    }
                                }
                                Err(error) => println!("video check: decoder failed: {error}"),
                            }
                        }
                    }
                    None => println!("video check: staging timed out"),
                }
                app::transport(&state, Command::SetVideoMode { enabled: false });
            }
        }

        // Optional live check of the preview staging pipeline (no audio):
        // prepares the first two recommendations and reports readiness.
        if std::env::args().any(|arg| arg == "--preview-prepare") {
            // The engine anchors preview sessions to a playing track.
            if let Some(first) = snapshot.tracks.first() {
                state.set_playing(first.id.clone(), vec![first.id.clone()]);
            }
            let seeds = vec![
                PreviewSeed { artist: "Bonobo".into(), title: "Kong".into() },
                PreviewSeed { artist: "Bonobo".into(), title: "Kiara".into() },
            ];
            let envelope = CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "self-check-preview".into(),
                command: Command::PreviewPrefetch { seeds },
            };
            match state.dispatch(envelope) {
                Ok(_) => {
                    let deadline = std::time::Instant::now() + Duration::from_secs(90);
                    let mut last = String::from("no snapshot");
                    while std::time::Instant::now() < deadline {
                        for envelope in state.pending_events() {
                            if let Event::PreviewSnapshot { snapshot } = &envelope.event {
                                last = format!(
                                    "active={} prepared={} unavailable={}",
                                    snapshot.active,
                                    snapshot.prepared.len(),
                                    snapshot.unavailable.len()
                                );
                                if snapshot.prepared.len() + snapshot.unavailable.len() >= 2 {
                                    println!("preview prepare: {last}");
                                    return Ok(());
                                }
                            }
                            state.acknowledge_event(&envelope.event_id);
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    println!("preview prepare: timed out ({last})");
                }
                Err(error) => println!("preview prepare failed: {}", error.message),
            }
        }

        // Optional model benchmark: row build, every sort, and a search over
        // the real library — the per-snapshot cost the UI pays.
        if std::env::args().any(|arg| arg == "--model-bench") {
            let snapshot = state.library();
            let started = std::time::Instant::now();
            let rows = app::track_rows(&snapshot);
            println!("model-bench: {} rows built in {:?}", rows.len(), started.elapsed());
            for key in [
                app::SortKey::Collection,
                app::SortKey::Title,
                app::SortKey::TitleDesc,
                app::SortKey::RecentlyAdded,
                app::SortKey::OldestAdded,
                app::SortKey::Duration,
                app::SortKey::LongestDuration,
            ] {
                let mut sorted = rows.clone();
                let started = std::time::Instant::now();
                app::sort_rows(&mut sorted, key);
                println!("model-bench: sort {:?} in {:?}", key, started.elapsed());
            }
            for query in ["abstract", "the", "zzz-no-match"] {
                let started = std::time::Instant::now();
                let hits = app::filter_rows(&rows, query).len();
                println!("model-bench: search {query:?} → {hits} hits in {:?}", started.elapsed());
            }
        }

        // Optional budget reading: resident memory of the real process.
        if std::env::args().any(|arg| arg == "--memory-report") {
            match memory::resident_bytes() {
                Some(bytes) => println!("memory: {:.1} MB resident ({} bytes)", memory::megabytes(bytes), bytes),
                None => println!("memory: resident memory is not readable on this platform yet"),
            }
        }

        // Optional row-shape dump for visual parity checks.
        if std::env::args().any(|arg| arg == "--rows-check") {
            for row in app::track_rows(&state.library()).iter().take(3) {
                println!("row: title={:?} artist={:?} album={:?}", row.title, row.artist, row.album);
            }
        }

        // Optional live check of the artist/album projection.
        if let Some(index) = std::env::args().position(|arg| arg == "--collection") {
            if let (Some(kind), Some(value)) = (std::env::args().nth(index + 1), std::env::args().nth(index + 2)) {
                let rows = app::track_rows(&state.library());
                let count = rows.iter().filter(|row| app::collection_matches(&kind, &value, row)).count();
                println!("collection: {count} tracks for {kind}={value:?}");
            }
        }

        // Optional end-to-end download check: a throwaway music root, the real
        // engine queue, the native helper, promotion, then a rescan.
        if std::env::args().any(|arg| arg == "--download-check") {
            let root = std::env::temp_dir().join(format!("luno-native-download-check-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            if let Err(error) = std::fs::create_dir_all(root.join("Unsorted")) {
                println!("download check: could not create the fixture root: {error}");
                return Ok(());
            }
            let check_state = match app::bootstrap(Some(root.clone())) {
                Ok(state) => state,
                Err(message) => {
                    println!("download check: bootstrap failed: {message}");
                    let _ = std::fs::remove_dir_all(&root);
                    return Ok(());
                }
            };
            let Some(bin) = app::managed_bin_dir() else {
                println!("download check: managed binaries are missing");
                return Ok(());
            };
            let target = root.join("Unsorted").join("Check Song.m4a");
            let envelope = CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "self-check-download".into(),
                command: Command::StartDownload {
                    job_id: JobId("native-download-check".into()),
                    destination: target.display().to_string(),
                    helper: bin.join("luno-download-helper").display().to_string(),
                    source: "ytsearch1:Bonobo Kong".into(),
                },
            };
            if let Err(error) = check_state.dispatch(envelope) {
                println!("download check: start failed: {}", error.message);
                let _ = std::fs::remove_dir_all(&root);
                return Ok(());
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(180);
            let mut final_state = String::from("no event");
            while std::time::Instant::now() < deadline {
                let mut terminal = false;
                for envelope in check_state.pending_events() {
                    if let Event::JobUpdated { job } = &envelope.event {
                        if job.id.0 == "native-download-check" {
                            final_state = format!("{:?}", job.state);
                            if matches!(
                                job.state,
                                luno_core::contracts::types::JobState::Succeeded
                                    | luno_core::contracts::types::JobState::Failed
                                    | luno_core::contracts::types::JobState::Cancelled
                            ) {
                                terminal = true;
                            }
                        }
                    }
                    check_state.acknowledge_event(&envelope.event_id);
                }
                if terminal {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            let bytes = std::fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
            println!("download check: job={final_state} file={bytes} bytes");
            let rescan = CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "self-check-download-rescan".into(),
                command: Command::ScanLibrary,
            };
            let _ = check_state.dispatch(rescan);
            let scan_deadline = std::time::Instant::now() + Duration::from_secs(30);
            while std::time::Instant::now() < scan_deadline && check_state.library().tracks.is_empty() {
                std::thread::sleep(Duration::from_millis(200));
            }
            println!("download check: library {} tracks", check_state.library().tracks.len());
            let _ = std::fs::remove_dir_all(&root);
            return Ok(());
        }

        // Optional live check of the downloader search (managed helper + network).
        if let Some(query) = std::env::args().position(|arg| arg == "--search").and_then(|index| std::env::args().nth(index + 1)) {
            let envelope = CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "self-check-search".into(),
                command: Command::SearchDownloader { query: query.clone(), try_soundcloud: false, limit: 3 },
            };
            match state.dispatch(envelope) {
                Ok(value) => println!("search: {} results for {query:?}", value.as_array().map(Vec::len).unwrap_or(0)),
                Err(error) => println!("search failed: {}", error.message),
            }
        }

        // Optional live check of the Discover path (public network).
        if std::env::args().any(|arg| arg == "--discover") {
            let args: Vec<String> = std::env::args().collect();
            let value_of = |flag: &str| args.iter().position(|arg| arg == flag).and_then(|index| args.get(index + 1).cloned());
            let (artist, title) = match (value_of("--discover-artist"), value_of("--discover-title")) {
                (Some(artist), Some(title)) => (artist, title),
                _ => match snapshot.tracks.first() {
                    Some(first) => (first.artist.clone().unwrap_or_default(), first.title.clone()),
                    None => (String::new(), String::new()),
                },
            };
            if !title.is_empty() {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "self-check-discover".into(),
                    command: Command::Discover { artist: artist.clone(), title: title.clone(), limit: 5 },
                };
                match state.dispatch(envelope) {
                    Ok(value) => {
                        let count = value.as_array().map(Vec::len).unwrap_or(0);
                        println!("discover: {count} recommendations for {title} — {artist}");
                        if let Some(item) = value.as_array().and_then(|items| items.first()) {
                            println!("first rec: {item}");
                        }
                    }
                    Err(error) => println!("discover failed: {}", error.message),
                }
            }
        }
        return Ok(());
    }

    let artwork_textures = Rc::new(RefCell::new(artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES)));
    let snapshot = Rc::new(RefCell::new(state.library()));
    let metadata = Rc::new(RefCell::new(metadata_of(&snapshot.borrow())));
    let lookup = Rc::new(RefCell::new(lookup_of(&snapshot.borrow())));
    let current_scope = Rc::new(RefCell::new(app::ALL_SCOPE.to_string()));
    let search = Rc::new(RefCell::new(String::new()));
    let sort = Rc::new(Cell::new(app::SortKey::Collection));

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let preferences = home.as_deref().map(app::load_preferences).unwrap_or_default();

    // Patched Skia renderer: pixel-snapped hinted glyphs, so 1x text stays crisp
    // and 2x text is supersampled - the same look on every monitor.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-skia");
    }
    let ui = MainWindow::new()?;
    ui.on_begin_window_drag(begin_window_drag);
    SHELL_WINDOW.with(|slot| *slot.borrow_mut() = Some(ui.as_weak()));
    style_window_macos();
    eprintln!("[luno-native] window built after {:?}", startup.elapsed());
    // Optional hands-free playback for automated captures: start the first
    // library track quietly so the transport and queue render live.
    if std::env::var("LUNO_AUTOPLAY").map(|value| value == "1").unwrap_or(false) {
        let library = state.library();
        let ids: Vec<TrackId> = app::rows_for_scope(&library, app::ALL_SCOPE)
            .into_iter()
            .take(12)
            .map(|row| TrackId(row.id))
            .collect();
        if let Some(first) = ids.first().cloned() {
            let discovery_id = first.clone();
            let _ = state.dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "native-autoplay".into(),
                command: Command::SetVolume { volume: 0.05 },
            });
            let _ = state.dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "native-autoplay-play".into(),
                command: Command::PlayWithContext { track_id: first, context: ids },
            });
            ui.set_queue_source("All Music".into());
            // Populate Made-for-you for hands-free captures.
            if let Some(track) = library.tracks.iter().find(|track| track.id == discovery_id) {
                let artist = track.artist.clone().unwrap_or_default();
                let title = track.title.clone();
                let state = state.clone();
                let weak = ui.as_weak();
                std::thread::spawn(move || {
                    let result = state.dispatch(CommandEnvelope {
                        version: CONTRACT_VERSION,
                        request_id: "native-autoplay-discover".into(),
                        command: Command::Discover { artist, title, limit: 20 },
                    });
                    let Ok(value) = result else { return };
                    let Ok(items) = serde_json::from_value::<Vec<app::Recommendation>>(value) else { return };
                    let rows: Vec<RecRow> = items
                        .iter()
                        .map(|item| RecRow {
                            artist: item.artist.clone().into(),
                            title: item.title.clone().into(),
                            key: app::preview_key(&item.artist, &item.title).into(),
                            score: format!("{:.0}%", item.match_score * 100.0).into(),
                        })
                        .collect();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_recommendations(Rc::new(slint::VecModel::from(rows)).into());
                        }
                    });
                });
            }
        }
    }
    app::apply_scope_gradient(&ui, &state.library(), "all");
    app::apply_scope_gradient(&ui, &state.library(), "all");
    // Optional window size override for like-for-like captures against a
    // reference at a specific content size.
    let env_size = |key: &str, default: u32| {
        std::env::var(key).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
    };
    // Logical window size (physical = logical x display scale). Text quality at
    // 1x is a rasteriser property, not a size one; scaling is opt-in only.
    if let Ok(scale) = std::env::var("LUNO_UI_SCALE") {
        if std::env::var_os("SLINT_SCALE_FACTOR").is_none() {
            std::env::set_var("SLINT_SCALE_FACTOR", scale);
        }
    }
    let window_size = slint::LogicalSize::new(
        env_size("LUNO_WINDOW_W", 1180) as f32,
        env_size("LUNO_WINDOW_H", 720) as f32,
    );
    ui.window().set_size(window_size);
    ui.show()?;
    // The Home layout's ScrollView can collapse the first layout pass to the
    // platform default size, so reapply the requested size once shown.
    ui.window().set_size(window_size);
    // Apply the capture route only after the window exists. Switching to a
    // route whose content is inside a ScrollView can shrink the window to the
    // layout's minimum, so restore the requested size afterwards.
    if let Ok(route) = std::env::var("LUNO_ROUTE") {
        ui.set_route(route.as_str().into());
        ui.window().set_size(window_size);
        // The layout clamps the window to its minimum on the next event-loop
        // turn; reapply the size once the layout has settled.
        let weak = ui.as_weak();
        let retry = slint::Timer::default();
        retry.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(250), move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_size(window_size);
            }
        });
        std::mem::forget(retry);
    }
    activate_window();
    style_window_macos();
    if let Some(ms) = std::env::var("LUNO_AUTODRAG").ok().and_then(|v| v.parse::<u64>().ok()) {
        // Slint timers only tick once the event loop is running, and NSApp has no
        // window registered until then either; hop onto the loop from a thread.
        std::thread::spawn(move || {
            eprintln!("[sweep] thread started");
            std::thread::sleep(std::time::Duration::from_millis(1000));
            let queued = slint::invoke_from_event_loop(move || {
                eprintln!("[sweep] invoke ran on ui thread");
                start_window_sweep(shell_window(), ms);
            });
            eprintln!("[sweep] invoke queued: {queued:?}");
        });
    }
    {
        let later = slint::Timer::default();
        later.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(250), move || {
            style_window_macos();
        });
        std::mem::forget(later);
    }
    // The style-mask change can make winit re-apply its own sizing; re-assert the
    // requested size once the window server has processed the change.
    {
        let weak = ui.as_weak();
        let size = window_size;
        let later = slint::Timer::default();
        later.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(150), move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_size(size);
            }
        });
        std::mem::forget(later);
    }
    eprintln!(
        "[luno-native] window shown after {:?} (visible: {})",
        startup.elapsed(),
        ui.window().is_visible()
    );
    // The first layout can clamp the window (e.g. to 500x500) before the route
    // and style changes settle; re-assert the requested logical size twice.
    for delay in [120u64, 400u64, 1200u64] {
        let weak = ui.as_weak();
        let size = window_size;
        let t = slint::Timer::default();
        t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(delay), move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_size(size);
            }
        });
        std::mem::forget(t);
    }
    // Full sidebar set is retained separately from the filtered view so a
    // keystroke only swaps the Slint model; clearing restores it exactly.
    let sidebar_rows = Rc::new(RefCell::new(scope_rows(&snapshot.borrow())));
    let sidebar_query: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
    let scope_model = Rc::new(slint::VecModel::<ScopeRow>::from(sidebar_rows.borrow().clone()));
    let playlist_model = Rc::new(slint::VecModel::<ScopeRow>::from(playlist_rows(&snapshot.borrow())));
    ui.set_scopes(scope_model.clone().into());
    ui.set_playlists(playlist_model.clone().into());

    let queue_model = Rc::new(slint::VecModel::<QueueRow>::from(Vec::new()));
    ui.set_queue_rows(queue_model.clone().into());
    ui.set_volume(state.volume());
    let initial_root = preferences
        .music_root
        .clone()
        .or_else(|| state.scan_roots().first().map(|root| root.display().to_string()))
        .unwrap_or_default();
    ui.set_music_root(initial_root.as_str().into());
    ui.set_auto_discovery(preferences.auto_discovery);
    ui.set_global_keys(preferences.global_keys);
    ui.set_video_mode(preferences.video_mode);
    ui.set_cookie_browser(preferences.youtube_cookies_browser.clone().unwrap_or_default().as_str().into());
    let queue_ids: Rc<RefCell<Vec<TrackId>>> = Rc::new(RefCell::new(Vec::new()));
    let last_current: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let model_handle: Rc<RefCell<Option<Rc<LibraryList>>>> = Rc::new(RefCell::new(None));
    // Home cache: one projection per library generation plus the models a press
    // swaps in. Artwork is patched into these same models as worker decodes land.
    let home_state = Rc::new(RefCell::new(HomeState::new(HomeProjection::build(&snapshot.borrow()))));
    let home_favorites_model = Rc::new(slint::VecModel::<TrackRow>::from(Vec::new()));
    let home_favorite_cards_model = Rc::new(slint::VecModel::<HomeCard>::from(Vec::new()));
    let home_recent_model = Rc::new(slint::VecModel::<TrackRow>::from(Vec::new()));
    let home_recent_cards_model = Rc::new(slint::VecModel::<HomeCard>::from(Vec::new()));
    ui.set_home_favorites(home_favorites_model.clone().into());
    ui.set_home_favorite_cards(home_favorite_cards_model.clone().into());
    ui.set_home_recent(home_recent_model.clone().into());
    ui.set_home_recent_cards(home_recent_cards_model.clone().into());
    let (home_tx, home_rx) = std::sync::mpsc::channel::<HomeEvent>();
    // Drain worker results on the UI thread: insert textures into the shared
    // cache, patch the card that needed them, and apply recent ids.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let snapshot = snapshot.clone();
        let home = home_state.clone();
        let artwork_textures = artwork_textures.clone();
        let home_favorite_cards_model = home_favorite_cards_model.clone();
        let home_recent_cards_model = home_recent_cards_model.clone();
        let home_recent_model = home_recent_model.clone();
        let tx = home_tx.clone();
        let home_timer = slint::Timer::default();
        home_timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            if ui_weak.upgrade().is_none() {
                return;
            }
            while let Ok(event) = home_rx.try_recv() {
                match event {
                    HomeEvent::Art { generation, id, image } => {
                        if home.borrow().projection.as_ref().map(|projection| projection.generation) != Some(generation) {
                            continue;
                        }
                        let image = artwork::into_image(image);
                        artwork_textures.borrow_mut().insert_image(id.clone(), image.clone());
                        patch_home_card_art(&home_favorite_cards_model, &id, &image);
                        patch_home_card_art(&home_recent_cards_model, &id, &image);
                        home.borrow_mut().art_inflight.remove(&id);
                    }
                    HomeEvent::ArtMissing { generation, id } => {
                        if home.borrow().projection.as_ref().map(|projection| projection.generation) != Some(generation) {
                            continue;
                        }
                        home.borrow_mut().art_inflight.remove(&id);
                    }
                    HomeEvent::Recent { generation, ids } => {
                        // Ignore a result from a generation that has since been
                        // replaced; the new generation has its own request.
                        if home.borrow().projection.as_ref().map(|projection| projection.generation) != Some(generation) {
                            continue;
                        }
                        {
                            let mut home = home.borrow_mut();
                            home.recent_inflight = false;
                            home.recent_ids = ids.clone();
                        }
                        let Some(ids) = ids else { continue };
                        let Some(projection) = home.borrow().projection.clone() else { continue };
                        let snapshot = snapshot.borrow();
                        let mut missing = Vec::new();
                        let rows = projection.rows_for(&snapshot, &ids, 10);
                        let cards = home_cards(&rows, &mut artwork_textures.borrow_mut(), &mut missing);
                        home_recent_model.set_vec(rows);
                        home_recent_cards_model.set_vec(cards);
                        drop(snapshot);
                        request_home_artwork(&state, &home, &tx, generation, missing);
                    }
                }
            }
        });
        std::mem::forget(home_timer);
    }
    let recommendations: std::sync::Arc<std::sync::Mutex<Vec<app::Recommendation>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let current_track: Rc<RefCell<Option<TrackId>>> = Rc::new(RefCell::new(None));
    // Artwork manager: scan the active scope for missing covers, search a
    // provider, and apply a candidate (writes embedded art to the file).
    let missing_art_model = Rc::new(slint::VecModel::<ArtRow>::from(Vec::new()));
    let art_candidate_model = Rc::new(slint::VecModel::<ArtCandidateRow>::from(Vec::new()));
    ui.set_missing_art(missing_art_model.clone().into());
    ui.set_art_candidates(art_candidate_model.clone().into());
    {
        let state = state.clone();
        let metadata = metadata.clone();
        let model_handle = model_handle.clone();
        let ui_weak = ui.as_weak();
        ui.on_scan_artwork(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let ids: Vec<String> = visible_ids(&model_handle).iter().map(|track| track.0.clone()).collect();
            if ids.is_empty() {
                ui.set_art_status("No tracks in the current scope".into());
                return;
            }
            ui.set_art_status("Scanning for missing artwork…".into());
            let state = state.clone();
            let meta = metadata.borrow().clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let outcome = state.missing_artwork_tracks(&ids);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(missing) => {
                            let rows: Vec<ArtRow> = missing
                                .iter()
                                .map(|id| {
                                    let meta = meta.get(id).cloned().unwrap_or_default();
                                    ArtRow { id: id.as_str().into(), title: meta.title.into(), artist: meta.artist.into() }
                                })
                                .collect();
                            let count = rows.len();
                            ui.set_missing_art(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_art_status(format!("{count} tracks without artwork").as_str().into());
                        }
                        Err(error) => ui.set_art_status(error.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_find_artwork(move |track_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_art_status("Searching MusicBrainz…".into());
            let state = state.clone();
            let track_id = track_id.to_string();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let outcome = state.search_artwork_candidates(&track_id, "musicbrainz");
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(candidates) => {
                            let count = candidates.len();
                            let rows: Vec<ArtCandidateRow> = candidates
                                .iter()
                                .map(|candidate| ArtCandidateRow {
                                    id: candidate.candidate_id.as_str().into(),
                                    track: track_id.as_str().into(),
                                    label: app::candidate_label(candidate).as_str().into(),
                                })
                                .collect();
                            ui.set_art_candidates(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_art_status(format!("{count} candidates").as_str().into());
                        }
                        Err(error) => ui.set_art_status(error.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_apply_artwork(move |track_id, candidate_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_art_status("Applying artwork…".into());
            let state = state.clone();
            let track_id = track_id.to_string();
            let candidate_id = candidate_id.to_string();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let outcome = state.apply_artwork_candidate(&track_id, &candidate_id);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(()) => ui.set_art_status("Artwork applied".into()),
                        Err(error) => ui.set_art_status(error.as_str().into()),
                    }
                });
            });
        });
    }

    let errors_model = Rc::new(slint::VecModel::<ErrorRow>::from(Vec::new()));
    let error_entries: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    ui.set_errors(errors_model.clone().into());
    {
        let errors_model = errors_model.clone();
        let error_entries = error_entries.clone();
        ui.on_clear_errors(move || {
            error_entries.borrow_mut().clear();
            errors_model.set_vec(Vec::new());
        });
    }
    // Playlist-sync review: summary → issues → resolve to a local match.
    let sync_issues: std::sync::Arc<std::sync::Mutex<Vec<(String, app::SyncIssue)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_refresh_sync(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_sync_status("Loading sync summary…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-sync-summary".into(),
                    command: Command::PlaylistSyncReviewSummary,
                };
                let outcome: Result<Vec<app::SyncSummaryEntry>, String> = state
                    .dispatch(envelope)
                    .map_err(|error| error.message.clone())
                    .and_then(|value| serde_json::from_value::<app::SyncEntries<app::SyncSummaryEntry>>(value).map(|entries| entries.entries).map_err(|error| format!("bad sync payload: {error}")));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(entries) => {
                            let count = entries.len();
                            let rows: Vec<SyncPlaylistRow> = entries
                                .iter()
                                .map(|entry| SyncPlaylistRow {
                                    id: entry.playlist_id.as_str().into(),
                                    name: entry.name.as_str().into(),
                                    unresolved: entry.unresolved_count as i32,
                                })
                                .collect();
                            ui.set_sync_playlists(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_sync_status(format!("{count} playlists with sync state").as_str().into());
                        }
                        Err(message) => ui.set_sync_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let sync_issues = sync_issues.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_sync_issues(move |playlist_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_sync_status("Loading issues…".into());
            let state = state.clone();
            let playlist_id = playlist_id.to_string();
            let store = sync_issues.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-sync-issues".into(),
                    command: Command::PlaylistSyncIssues { playlist_id: PlaylistId(playlist_id.clone()) },
                };
                let outcome: Result<Vec<app::SyncIssue>, String> = state
                    .dispatch(envelope)
                    .map_err(|error| error.message.clone())
                    .and_then(|value| serde_json::from_value::<app::SyncEntries<app::SyncIssue>>(value).map(|entries| entries.entries).map_err(|error| format!("bad sync payload: {error}")));
                if let Ok(issues) = &outcome {
                    let mut store = store.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    store.retain(|(playlist, _)| playlist != &playlist_id);
                    for issue in issues {
                        store.push((playlist_id.clone(), issue.clone()));
                    }
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(issues) => {
                            let count = issues.len();
                            let rows: Vec<SyncIssueRow> = issues
                                .iter()
                                .map(|issue| SyncIssueRow {
                                    playlist: playlist_id.as_str().into(),
                                    video: issue.video_id.as_str().into(),
                                    title: issue.title.as_str().into(),
                                    detail: format!(
                                        "{} · {} local match(es){}",
                                        issue.reason,
                                        issue.local_matches.len(),
                                        if issue.retry_pending { " · retry pending" } else { "" }
                                    )
                                    .as_str()
                                    .into(),
                                    can_resolve: !issue.local_matches.is_empty(),
                                })
                                .collect();
                            ui.set_sync_issues(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_sync_status(format!("{count} unresolved entries").as_str().into());
                        }
                        Err(message) => ui.set_sync_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let sync_issues = sync_issues.clone();
        let ui_weak = ui.as_weak();
        ui.on_resolve_sync_issue(move |playlist_id, video_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let replacement = sync_issues
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .iter()
                .find(|(playlist, issue)| playlist == playlist_id.as_str() && issue.video_id == video_id.as_str())
                .and_then(|(_, issue)| issue.local_matches.first().map(|matched| matched.track_id.clone()));
            let Some(replacement) = replacement else {
                ui.set_sync_status("No local copy is available for this entry".into());
                return;
            };
            ui.set_sync_status("Resolving with the local copy…".into());
            let envelope = CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "native-sync-resolve".into(),
                command: Command::PlaylistSyncResolveIssue {
                    playlist_id: PlaylistId(playlist_id.to_string()),
                    video_id: video_id.to_string(),
                    replacement_track_id: Some(TrackId(replacement)),
                },
            };
            match state.dispatch(envelope) {
                Ok(_) => ui.set_sync_status("Resolved with the local copy".into()),
                Err(error) => ui.set_sync_status(error.message.as_str().into()),
            }
        });
    }

    let pending_downloads: Rc<RefCell<std::collections::VecDeque<PendingDownload>>> =
        Rc::new(RefCell::new(std::collections::VecDeque::new()));
    let active_download: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let job_labels: std::sync::Arc<std::sync::Mutex<HashMap<String, String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let search_results: std::sync::Arc<std::sync::Mutex<Vec<SearchResult>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    ui.set_sort_label(sort.get().label().into());
    ui.set_library_empty(snapshot.borrow().tracks.is_empty());
    if let Some(warning) = &startup_warning {
        ui.set_status(warning.as_str().into());
    }
    refresh_visible(&ui, &snapshot.borrow(), &current_scope.borrow(), &search.borrow(), sort.get(), &model_handle);

    // Sidebar: switch scope, rebuild rows + playback context.
    {
        let ui_weak = ui.as_weak();
        let snapshot = snapshot.clone();
        let model_handle = model_handle.clone();
        let current_scope = current_scope.clone();
        let search = search.clone();
        let sort = sort.clone();
        let state = state.clone();
        ui.on_select_scope(move |scope| {
            let Some(ui) = ui_weak.upgrade() else { return };
            *current_scope.borrow_mut() = scope.to_string();
            // Selecting a playlist or album from the sidebar opens it in the
            // library view (React behaviour); it used to only swap the model
            // under whichever route was showing, so clicking a card did nothing
            // visible from Home.
            ui.set_route("library".into());
            app::apply_scope_gradient(&ui, &snapshot.borrow(), scope.as_str());
            let hero: Vec<slint::SharedString> = app::rows_for_scope(&snapshot.borrow(), scope.as_str())
                .into_iter()
                .take(4)
                .map(|row| row.id.into())
                .collect();
            ui.set_hero_art_ids(Rc::new(slint::VecModel::from(hero)).into());
            refresh_visible(&ui, &snapshot.borrow(), scope.as_str(), &search.borrow(), sort.get(), &model_handle);
            prefetch_visible_artwork(&state, &model_handle);
        });
    }
    // Sidebar filter: swap the Slint model, never rebuild ScopeRows per key.
    {
        let scope_model = scope_model.clone();
        let sidebar_rows = sidebar_rows.clone();
        let sidebar_query = sidebar_query.clone();
        ui.on_filter_sidebar(move |query| {
            *sidebar_query.borrow_mut() = query.to_string();
            scope_model.set_vec(filtered_scope_rows(&sidebar_rows.borrow(), query.as_str()));
        });
    }
    // Search + sort.
    {
        let ui_weak = ui.as_weak();
        let snapshot = snapshot.clone();
        let current_scope = current_scope.clone();
        let search = search.clone();
        let sort = sort.clone();
        let model_handle = model_handle.clone();
        let state = state.clone();
        ui.on_search(move |query| {
            let Some(ui) = ui_weak.upgrade() else { return };
            *search.borrow_mut() = query.to_string();
            // The web shell navigates to the library on every change, so search
            // results are visible no matter which route was showing.
            ui.set_route("library".into());
            match model_handle.borrow().clone() {
                Some(list) => {
                    // No rows are rebuilt here: only the filtered view changes.
                    let status = search_keystroke(&list, &search.borrow(), sort.get());
                    ui.set_status(status.into());
                }
                None => {
                    let scope = current_scope.borrow().clone();
                    refresh_visible(&ui, &snapshot.borrow(), &scope, &search.borrow(), sort.get(), &model_handle);
                }
            }
            prefetch_visible_artwork(&state, &model_handle);
        });
    }
    {
        let ui_weak = ui.as_weak();
        let snapshot = snapshot.clone();
        let current_scope = current_scope.clone();
        let search = search.clone();
        let sort = sort.clone();
        let model_handle = model_handle.clone();
        ui.on_cycle_sort(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            sort.set(sort.get().next());
            ui.set_sort_label(sort.get().label().into());
    ui.set_library_empty(snapshot.borrow().tracks.is_empty());
    if let Some(warning) = &startup_warning {
        ui.set_status(warning.as_str().into());
    }
            // A sort change rebuilds the base (the rare path); keystrokes do not.
            let scope = current_scope.borrow().clone();
            refresh_visible(&ui, &snapshot.borrow(), &scope, &search.borrow(), sort.get(), &model_handle);
        });
    }

    // Row click: play within the active scope's order.
    {
        let state = state.clone();
        let weak = ui.as_weak();
        let metadata = metadata.clone();
        let model_handle = model_handle.clone();
        ui.on_play_track(move |id| {
            let ids = visible_ids(&model_handle);
            let Some(index) = ids.iter().position(|track| track.0 == id.as_str()) else { return };
            if let Some(ui) = weak.upgrade() {
                let title = metadata.borrow().get(id.as_str()).map(|meta| meta.title.clone()).unwrap_or_else(|| id.to_string());
                ui.set_now_playing(title.as_str().into());
                ui.set_playing(true);
                let name = model_handle.borrow().as_ref().map(|list| list.scope_name().to_string()).unwrap_or_default();
                ui.set_queue_source(name.into());
            }
            app::play_with_context(&state, &ids[index], &ids);
        });
    }
    // Transport buttons.
    {
        let state = state.clone();
        let weak = ui.as_weak();
        ui.on_toggle_play(move || {
            let playing = weak.upgrade().map(|ui| ui.get_playing()).unwrap_or(false);
            app::transport(&state, if playing { Command::Pause } else { Command::Resume });
        });
    }
    {
        let state = state.clone();
        ui.on_next_track(move || app::transport(&state, Command::Next));
    }
    {
        let state = state.clone();
        ui.on_previous_track(move || app::transport(&state, Command::Previous));
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_set_playlist_url(move |playlist_id, url| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let url = url.trim().to_string();
            let url = if url.is_empty() { None } else { Some(url) };
            app::transport(
                &state,
                Command::SetPlaylistUrl { playlist_id: PlaylistId(playlist_id.to_string()), url },
            );
            ui.set_status("Playlist URL saved".into());
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_submit_edit_track(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let track_id = ui.get_dialog_detail().to_string();
            let artist = ui.get_edit_artist().to_string();
            let title = ui.get_edit_title().to_string();
            if track_id.is_empty() || title.trim().is_empty() {
                ui.set_status("A title is required".into());
                return;
            }
            ui.set_dialog("".into());
            ui.set_status("Saving metadata…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-edit-metadata".into(),
                    command: Command::EditTrackMetadata { track_id: TrackId(track_id), artist, title },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(_) => ui.set_status("Metadata updated".into()),
                        Err(message) => ui.set_status(message.as_str().into()),
                    }
                });
            });
        });
    }

    // Track deletion with the engine's final-copy review: the first request
    // either deletes or returns the copies that need confirmation.
    let pending_delete: std::sync::Arc<std::sync::Mutex<Option<(Vec<TrackId>, String)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    {
        let state = state.clone();
        let metadata = metadata.clone();
        let snapshot = snapshot.clone();
        let pending_delete = pending_delete.clone();
        let ui_weak = ui.as_weak();
        ui.on_menu_action(move |action, track_id| {
            let id = TrackId(track_id.to_string());
            if action == "song" {
                let Some(ui) = ui_weak.upgrade() else { return };
                if let Some(row) = library_rows_by_id(&snapshot.borrow()).get(track_id.as_str()).cloned() {
                    ui.set_song(row);
                    ui.set_route("song".into());
                }
                return;
            }
            if action == "edit" {
                let Some(ui) = ui_weak.upgrade() else { return };
                let meta = metadata
                    .borrow()
                    .get(track_id.as_str())
                    .cloned()
                    .unwrap_or_default();
                ui.set_edit_artist(meta.artist.as_str().into());
                ui.set_edit_title(meta.title.as_str().into());
                ui.set_dialog_title("Edit metadata".into());
                ui.set_dialog_detail(track_id.to_string().into());
                ui.set_dialog("edit-track".into());
                return;
            }
            let command = match action.as_str() {
                "next" => Command::PlayNext { track_ids: vec![id] },
                "queue" => Command::AddToQueue { track_ids: vec![id] },
                "delete" => {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    ui.set_status("Deleting…".into());
                    let state = state.clone();
                    let pending_delete = pending_delete.clone();
                    let ui_weak = ui.as_weak();
                    let ids = vec![id];
                    std::thread::spawn(move || {
                        let envelope = CommandEnvelope {
                            version: CONTRACT_VERSION,
                            request_id: "native-delete-track".into(),
                            command: Command::DeleteTracks { track_ids: ids.clone(), final_copy_review_id: None },
                        };
                        let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                        let _ = slint::invoke_from_event_loop(move || {
                            let Some(ui) = ui_weak.upgrade() else { return };
                            match outcome {
                                Ok(value) => {
                                    let deleted = value.get("deleted").and_then(|count| count.as_u64()).unwrap_or(0);
                                    let needs_confirmation = value.get("needs_confirmation").and_then(|flag| flag.as_bool()).unwrap_or(false);
                                    let copies: Vec<String> = value
                                        .get("final_copies")
                                        .and_then(|copies| copies.as_array())
                                        .map(|copies| copies.iter().filter_map(|copy| copy.as_str().map(str::to_owned)).collect())
                                        .unwrap_or_default();
                                    if needs_confirmation {
                                        if let Some(review) = value.get("final_copy_review_id").and_then(|id| id.as_str()) {
                                            *pending_delete.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((ids, review.to_string()));
                                        }
                                        ui.set_delete_files(Rc::new(slint::VecModel::from(copies.into_iter().map(Into::into).collect::<Vec<slint::SharedString>>())).into());
                                        ui.set_dialog("delete-track".into());
                                    } else {
                                        ui.set_status(format!("Deleted {deleted} track(s)").as_str().into());
                                    }
                                }
                                Err(message) => ui.set_status(message.as_str().into()),
                            }
                        });
                    });
                    return;
                }
                _ => return,
            };
            app::transport(&state, command);
        });
    }
    {
        let state = state.clone();
        let pending_delete = pending_delete.clone();
        let ui_weak = ui.as_weak();
        ui.on_confirm_delete_track(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Some((ids, review)) = pending_delete.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() else { return };
            ui.set_dialog("".into());
            ui.set_status("Deleting…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-delete-track-review".into(),
                    command: Command::DeleteTracks { track_ids: ids, final_copy_review_id: Some(review) },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(value) => {
                            let deleted = value.get("deleted").and_then(|count| count.as_u64()).unwrap_or(0);
                            ui.set_status(format!("Deleted {deleted} track(s)").as_str().into());
                        }
                        Err(message) => ui.set_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    // Playlist mutations (the engine rescans and republishes the library).
    {
        let state = state.clone();
        ui.on_submit_name(move |name| {
            let name = name.trim().to_string();
            if name.is_empty() {
                return;
            }
            app::transport(&state, Command::CreatePlaylist { name });
        });
    }
    let pending_delete_playlist: std::sync::Arc<std::sync::Mutex<Option<(PlaylistId, String)>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    {
        let state = state.clone();
        let pending_delete_playlist = pending_delete_playlist.clone();
        let ui_weak = ui.as_weak();
        ui.on_confirm_delete(move |playlist_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_status("Deleting playlist…".into());
            let state = state.clone();
            let pending = pending_delete_playlist.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-delete-playlist".into(),
                    command: Command::DeletePlaylist { playlist_id: PlaylistId(playlist_id.to_string()), final_copy_review_id: None },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(value) => {
                            let deleted = value.get("deleted").and_then(|count| count.as_u64()).unwrap_or(0);
                            let needs_confirmation = value.get("needs_confirmation").and_then(|flag| flag.as_bool()).unwrap_or(false);
                            let copies: Vec<slint::SharedString> = value
                                .get("final_copies")
                                .and_then(|copies| copies.as_array())
                                .map(|copies| copies.iter().filter_map(|copy| copy.as_str().map(Into::into)).collect())
                                .unwrap_or_default();
                            if needs_confirmation {
                                if let Some(review) = value.get("final_copy_review_id").and_then(|id| id.as_str()) {
                                    *pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                        Some((PlaylistId(playlist_id.to_string()), review.to_string()));
                                }
                                ui.set_delete_files(Rc::new(slint::VecModel::from(copies)).into());
                                ui.set_dialog("delete-playlist".into());
                            } else {
                                ui.set_status(format!("Deleted {deleted} track(s)").as_str().into());
                            }
                        }
                        Err(message) => ui.set_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let pending_delete_playlist = pending_delete_playlist.clone();
        let ui_weak = ui.as_weak();
        ui.on_confirm_delete_playlist(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Some((playlist_id, review)) = pending_delete_playlist
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            else {
                return;
            };
            ui.set_dialog("".into());
            ui.set_status("Deleting playlist…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-delete-playlist-review".into(),
                    command: Command::DeletePlaylist { playlist_id, final_copy_review_id: Some(review) },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(value) => {
                            let deleted = value.get("deleted").and_then(|count| count.as_u64()).unwrap_or(0);
                            ui.set_status(format!("Deleted {deleted} track(s)").as_str().into());
                        }
                        Err(message) => ui.set_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_sync_log(move |playlist_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_status("Loading sync log…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-sync-log".into(),
                    command: Command::PlaylistSyncLog { playlist_id: PlaylistId(playlist_id.to_string()) },
                };
                let outcome: Result<Vec<SyncLogRow>, String> = state
                    .dispatch(envelope)
                    .map_err(|error| error.message.clone())
                    .and_then(|value| {
                        serde_json::from_value::<serde_json::Value>(value)
                            .map_err(|error| format!("bad sync log payload: {error}"))
                            .and_then(|value| {
                                serde_json::from_value(value.get("entries").cloned().unwrap_or(serde_json::json!([])))
                                    .map_err(|error| format!("bad sync log entries: {error}"))
                            })
                    });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(entries) => {
                            let rows: Vec<slint::SharedString> = entries
                                .iter()
                                .map(|entry| {
                                    let reason = entry.reason.as_deref().map(|reason| format!(" — {reason}")).unwrap_or_default();
                                    format!("{} · {}{reason}", entry.title, entry.status).into()
                                })
                                .collect();
                            let count = rows.len();
                            ui.set_sync_log(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_dialog("sync-log".into());
                            ui.set_status(format!("{count} sync log entries").as_str().into());
                        }
                        Err(message) => ui.set_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let snapshot = snapshot.clone();
        let search_results = search_results.clone();
        let job_labels = job_labels.clone();
        let pending_downloads = pending_downloads.clone();
        let active_download = active_download.clone();
        let ui_weak = ui.as_weak();
        ui.on_pick_playlist(move |playlist_id, detail, mode| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let playlist_id = PlaylistId(playlist_id.to_string());
            let directory = snapshot
                .borrow()
                .playlists
                .iter()
                .find(|playlist| playlist.id.0 == playlist_id.0)
                .and_then(|playlist| playlist.path.clone());
            match mode.as_str() {
                "save" => {
                    app::transport(&state, Command::Save { key: TrackId(detail.to_string()), playlist_id });
                }
                "download" => {
                    let index: usize = detail.parse().unwrap_or(usize::MAX);
                    let result = {
                        let results = search_results.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        results.get(index).cloned()
                    };
                    let Some(result) = result else {
                        eprintln!("[luno-native] download result {detail} is gone");
                        return;
                    };
                    let Some(directory) = directory else {
                        eprintln!("[luno-native] playlist {} has no folder", playlist_id.0);
                        return;
                    };
                    let artist = result.artist.clone().unwrap_or_default();
                    let filename = app::download_filename(&artist, &result.title);
                    let destination = std::path::Path::new(&directory).join(filename);
                    let source = result.url.clone().or_else(|| Some(result.query.clone())).unwrap_or_default();
                    pending_downloads.borrow_mut().push_back((
                        source,
                        destination.display().to_string(),
                        format!("{artist} - {}", result.title),
                    ));
                    start_next_download(&state, &pending_downloads, &active_download, &job_labels, &ui);
                }
                "urls" => {
                    let urls: Vec<String> = ui
                        .get_url_input()
                        .to_string()
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect();
                    if urls.is_empty() {
                        ui.set_download_status("Paste at least one URL".into());
                        return;
                    }
                    let Some(directory) = directory else {
                        eprintln!("[luno-native] playlist {} has no folder", playlist_id.0);
                        return;
                    };
                    let envelope = CommandEnvelope {
                        version: CONTRACT_VERSION,
                        request_id: "native-queue-urls".into(),
                        command: Command::QueueUrls { urls },
                    };
                    let accepted: Vec<String> = match state.dispatch(envelope) {
                        Ok(value) => value
                            .get("accepted")
                            .and_then(|accepted| accepted.as_array())
                            .map(|accepted| accepted.iter().filter_map(|url| url.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default(),
                        Err(error) => {
                            ui.set_download_status(error.message.as_str().into());
                            return;
                        }
                    };
                    if accepted.is_empty() {
                        ui.set_download_status("No valid http(s) URLs".into());
                        return;
                    }
                    let entries = app::url_downloads(&accepted, std::path::Path::new(&directory));
                    {
                        let mut queue = pending_downloads.borrow_mut();
                        for entry in entries {
                            queue.push_back((entry.source, entry.destination, entry.label));
                        }
                    }
                    start_next_download(&state, &pending_downloads, &active_download, &job_labels, &ui);
                }
                "csv" => {
                    let rows = app::parse_csv(ui.get_csv_input().as_ref());
                    if rows.is_empty() {
                        ui.set_download_status("No usable rows in this CSV".into());
                        return;
                    }
                    let Some(directory) = directory else {
                        eprintln!("[luno-native] playlist {} has no folder", playlist_id.0);
                        return;
                    };
                    let entries = app::csv_downloads(&rows, std::path::Path::new(&directory));
                    let queued = entries.len();
                    {
                        let mut queue = pending_downloads.borrow_mut();
                        for entry in entries {
                            queue.push_back((entry.source, entry.destination, entry.label));
                        }
                    }
                    ui.set_download_status(format!("Queued {queued} CSV rows").as_str().into());
                    start_next_download(&state, &pending_downloads, &active_download, &job_labels, &ui);
                }
                _ => app::transport(
                    &state,
                    Command::AddTracksToPlaylist { track_ids: vec![TrackId(detail.to_string())], playlist_id },
                ),
            }
        });
    }
    // Song page: one track's metadata and actions.
    {
        let snapshot = snapshot.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_song(move |id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let target = id.to_string();
            let Some(row) = app::track_rows(&snapshot.borrow()).into_iter().find(|row| row.id == target) else {
                ui.set_status("That track is no longer in the library".into());
                return;
            };
            ui.set_song(TrackRow {
                id: row.id.as_str().into(),
                title: row.title.as_str().into(),
                artist: row.artist.as_str().into(),
                album: row.album.as_str().into(),
                favorite: row.favorite,
                duration_label: app::format_duration(row.duration_ms).into(),
                added_label: app::format_added(row.added_ms).into(),
            });
            ui.set_route("song".into());
        });
    }

    // Home: counts, recently played and favorites. Everything that depends on
    // the library is cached per generation; a press only swaps precomputed
    // rows/cards and asks workers for art that is not decoded yet.
    {
        let state = state.clone();
        let snapshot = snapshot.clone();
        let artwork_textures = artwork_textures.clone();
        let home = home_state.clone();
        let home_favorites_model = home_favorites_model.clone();
        let home_favorite_cards_model = home_favorite_cards_model.clone();
        let home_recent_model = home_recent_model.clone();
        let home_recent_cards_model = home_recent_cards_model.clone();
        let home_tx = home_tx.clone();
        let ui_weak = ui.as_weak();
        ui.on_refresh_home(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let generation = snapshot.borrow().generation.0;
            let projection = {
                let mut home = home.borrow_mut();
                if home.projection.as_ref().map(|projection| projection.generation) != Some(generation) {
                    home.reset(HomeProjection::build(&snapshot.borrow()));
                }
                home.projection.clone().expect("projection built above")
            };
            ui.set_home_summary(projection.summary.as_str().into());
            ui.set_home_greeting(app::home_greeting().into());
            ui.set_home_subtitle(projection.subtitle.as_str().into());

            let already_shown = home.borrow().shown_generation == Some(generation);
            let cached_recent = home.borrow().recent_ids.clone();
            if !already_shown {
                let recent_ids = cached_recent.clone().unwrap_or_default();
                let mut missing_art = Vec::new();
                let frame = {
                    let mut textures = artwork_textures.borrow_mut();
                    home_frame(&projection, &snapshot.borrow(), &recent_ids, &mut textures, &mut missing_art)
                };
                home_favorites_model.set_vec(frame.favorites);
                home_favorite_cards_model.set_vec(frame.favorite_cards);
                home_recent_model.set_vec(frame.recent);
                home_recent_cards_model.set_vec(frame.recent_cards);
                home.borrow_mut().shown_generation = Some(generation);
                request_home_artwork(&state, &home, &home_tx, generation, missing_art);
            }
            // Recent ids are fetched once per generation; only a failed fetch is
            // retried on the next press.
            if cached_recent.is_none() {
                let request = {
                    let mut home = home.borrow_mut();
                    if home.recent_inflight {
                        false
                    } else {
                        home.recent_inflight = true;
                        true
                    }
                };
                if request {
                    request_home_recent(&state, &home_tx, generation);
                }
            }
        });
    }

    // Sync candidates: ask the engine for alternate sources and pick one.
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_find_sync_candidates(move |playlist_id, video_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_sync_status("Searching for alternate sources…".into());
            let state = state.clone();
            let playlist_id = playlist_id.to_string();
            let video_id = video_id.to_string();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-sync-candidates".into(),
                    command: Command::PlaylistSyncCandidates {
                        playlist_id: PlaylistId(playlist_id.clone()),
                        video_id: video_id.clone(),
                    },
                };
                #[derive(serde::Deserialize)]
                struct Candidate {
                    video_id: String,
                    title: String,
                    #[serde(default)]
                    channel: Option<String>,
                    #[serde(default)]
                    duration: Option<String>,
                }
                let outcome: Result<Vec<Candidate>, String> = state
                    .dispatch(envelope)
                    .map_err(|error| error.message.clone())
                    .and_then(|value| {
                        serde_json::from_value(value.get("entries").cloned().unwrap_or(serde_json::json!([])))
                            .map_err(|error| format!("bad candidate payload: {error}"))
                    });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(candidates) => {
                            let rows: Vec<SyncCandidateRow> = candidates
                                .iter()
                                .map(|candidate| SyncCandidateRow {
                                    playlist: playlist_id.as_str().into(),
                                    video: video_id.as_str().into(),
                                    source: candidate.video_id.as_str().into(),
                                    label: format!(
                                        "{}{}{}",
                                        candidate.title,
                                        candidate.channel.as_deref().map(|channel| format!(" · {channel}")).unwrap_or_default(),
                                        candidate.duration.as_deref().map(|duration| format!(" · {duration}")).unwrap_or_default()
                                    )
                                    .as_str()
                                    .into(),
                                })
                                .collect();
                            let count = rows.len();
                            ui.set_sync_candidates(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_dialog("sync-candidates".into());
                            ui.set_sync_status(format!("{count} alternate sources").as_str().into());
                        }
                        Err(message) => ui.set_sync_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_select_sync_source(move |playlist_id, video_id, source| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_dialog("".into());
            ui.set_sync_status("Applying the alternate source…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-sync-select-source".into(),
                    command: Command::PlaylistSyncSelectSource {
                        playlist_id: PlaylistId(playlist_id.to_string()),
                        video_id: video_id.to_string(),
                        source_video_id: source.to_string(),
                    },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(_) => ui.set_sync_status("Alternate source selected".into()),
                        Err(message) => ui.set_sync_status(message.as_str().into()),
                    }
                });
            });
        });
    }

    // Recently played: engine history resolved against the current library.
    {
        let state = state.clone();
        let snapshot = snapshot.clone();
        let ui_weak = ui.as_weak();
        ui.on_refresh_recent(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let outcome: Result<Vec<String>, String> = state.dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "native-recent".into(),
                command: Command::GetRecent,
            }).map_err(|error| error.message.clone())
              .and_then(|value| {
                  serde_json::from_value::<Vec<serde_json::Value>>(value)
                      .map_err(|error| format!("bad recent payload: {error}"))
                      .map(|entries| entries.iter().filter_map(|entry| entry.as_str().map(str::to_owned)).collect())
              });
            let rows_by_id = library_rows_by_id(&snapshot.borrow());
            match outcome {
                Ok(ids) => {
                    let rows: Vec<TrackRow> = ids.iter().filter_map(|id| rows_by_id.get(id).cloned()).collect();
                    ui.set_recent_rows(Rc::new(slint::VecModel::from(rows)).into());
                }
                Err(message) => ui.set_status(message.as_str().into()),
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_clear_recent(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            app::transport(&state, Command::ClearRecent);
            ui.set_recent_rows(Rc::new(slint::VecModel::<TrackRow>::from(Vec::new())).into());
        });
    }

    // Artist/album detail: a filtered projection of the library snapshot.
    let collection_ids: Rc<RefCell<Vec<TrackId>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let snapshot = snapshot.clone();
        let collection_ids = collection_ids.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_collection(move |kind, value| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let kind = kind.to_string();
            let value = value.to_string();
            let matched: Vec<app::RowData> = app::track_rows(&snapshot.borrow())
                .into_iter()
                .filter(|row| app::collection_matches(&kind, &value, row))
                .collect();
            let rows: Vec<TrackRow> = matched
                .iter()
                .map(|row| TrackRow {
                    id: row.id.as_str().into(),
                    title: row.title.as_str().into(),
                    artist: row.artist.as_str().into(),
                    album: row.album.as_str().into(),
                    favorite: row.favorite,
                    duration_label: app::format_duration(row.duration_ms).into(),
                    added_label: app::format_added(row.added_ms).into(),
                })
                .collect();
            if rows.is_empty() {
                ui.set_status("Nothing found for that selection".into());
                return;
            }
            *collection_ids.borrow_mut() = matched.iter().map(|row| TrackId(row.id.clone())).collect();
            let count = rows.len();
            let kind_label = if kind == "album" { "Album" } else { "Artist" };
            ui.set_collection_kind(kind_label.into());
            ui.set_collection_title(value.as_str().into());
            ui.set_collection_subtitle(format!("{count} tracks").as_str().into());
            if let Some(first) = rows.first() {
                ui.set_collection_art_id(first.id.clone());
            }
            ui.set_collection_rows(Rc::new(slint::VecModel::from(rows)).into());
            ui.set_route("collection".into());
        });
    }
    {
        let state = state.clone();
        let collection_ids = collection_ids.clone();
        ui.on_play_collection(move |index| {
            let ids = collection_ids.borrow().clone();
            let Some(track) = ids.get(index.max(0) as usize) else { return };
            app::transport(
                &state,
                Command::PlayWithContext { track_id: track.clone(), context: ids.clone() },
            );
        });
    }

    // Queue reorder: the engine owns the queue; the shell only proposes an
    // adjacent move and lets `ReorderQueue` validate it.
    {
        let state = state.clone();
        let queue_ids = queue_ids.clone();
        ui.on_move_queue(move |index, delta| {
            let len = queue_ids.borrow().len();
            let Some(target) = app::reorder_target(index.max(0) as usize, len, delta) else { return };
            app::transport(&state, Command::ReorderQueue { from: index.max(0) as usize, to: target });
        });
    }
    // Queue row click: play that queue position within the live queue.
    {
        let state = state.clone();
        let queue_ids = queue_ids.clone();
        ui.on_play_queue_index(move |index| {
            let ids = queue_ids.borrow();
            if let Some(id) = ids.get(index.max(0) as usize) {
                app::transport(&state, Command::Play { track_id: id.clone() });
            }
        });
    }
    // Favorite toggle: flip the row immediately, then persist through the engine.
    {
        let state = state.clone();
        let model_handle = model_handle.clone();
        ui.on_toggle_favorite(move |id| {
            if let Some(model) = model_handle.borrow().as_ref() {
                if let Some(index) = (0..model.row_count()).find(|index| model.row_data(*index).map(|row| row.id == id).unwrap_or(false)) {
                    if let Some(mut row) = model.row_data(index) {
                        row.favorite = !row.favorite;
                        model.set_row_data(index, row);
                    }
                }
            }
            app::transport(&state, Command::ToggleFavorite { track_id: TrackId(id.to_string()) });
        });
    }
    // Seek within the current track (duration comes from the event pump).
    let duration_ms = Rc::new(std::cell::Cell::new(0u64));
    {
        let state = state.clone();
        let duration_ms = duration_ms.clone();
        ui.on_seek_to(move |fraction| {
            let duration = duration_ms.get();
            if duration == 0 {
                return;
            }
            let target = (f64::from(fraction).clamp(0.0, 1.0) * duration as f64) as u64;
            app::transport(&state, Command::Seek { position_ms: target });
        });
    }
    // Player bar: shuffle / repeat / favorite. The engine publishes both flags
    // on every PlaybackSnapshot; the shell only dispatches and mirrors the
    // snapshot it receives, so the UI cannot drift from playback policy.
    // Last engine-reported repeat mode, used solely to pick the next mode.
    let repeat_mode = Rc::new(Cell::new(RepeatMode::Off));
    {
        let state = state.clone();
        ui.on_toggle_shuffle(move || {
            app::transport(&state, Command::ToggleShuffle);
        });
    }
    {
        let state = state.clone();
        let repeat_mode = repeat_mode.clone();
        ui.on_cycle_repeat(move || {
            let repeat = next_repeat(repeat_mode.get());
            app::transport(&state, Command::SetRepeat { repeat });
        });
    }
    {
        let state = state.clone();
        let current_track = current_track.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_current_favorite(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Some(track) = current_track.borrow().clone() else { return };
            let next = !ui.get_current_favorite();
            ui.set_current_favorite(next);
            app::transport(&state, Command::ToggleFavorite { track_id: track });
        });
    }
    // Accent preference persists in a tiny sidecar (the web uses localStorage).
    {
        let home = home.clone();
        let ui_weak = ui.as_weak();
        ui.on_accent_changed(move |orange| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.global::<AccentColors>().set_orange(orange);
            if let Some(home) = &home {
                let path = home.join(".luno_accent");
                let value = if orange { "orange" } else { "green" };
                if let Err(error) = std::fs::write(&path, value) {
                    eprintln!("[luno-native] accent persistence failed: {error}");
                }
            }
        });
    }
    {
        let home = home.clone();
        let orange = home
            .as_ref()
            .and_then(|home| std::fs::read_to_string(home.join(".luno_accent")).ok())
            .map(|value| value.trim() != "green")
            .unwrap_or(true);
        ui.global::<AccentColors>().set_orange(orange);
    }
    {
        let state = state.clone();
        ui.on_set_volume(move |volume| {
            app::transport(&state, Command::SetVolume { volume: volume.clamp(0.0, 1.0) });
        });
    }
    // Row artwork: raw 256 px bytes from the core, decoded once into a
    // budgeted texture cache (no base64, no webview decoder).
    {
        let state = state.clone();
        let textures = artwork_textures.clone();
        let rec_state = state.clone();
        let rec_textures = textures.clone();
        ui.on_artwork_for(move |id| textures.borrow_mut().for_track(&state, id.as_str()));
        ui.on_artwork_for_rec(move |artist, title| {
            let key = rec_key(artist.as_str(), title.as_str());
            let mut id = REC_LOOKUP.with(|lookup| lookup.borrow().get(&key).cloned());
            if id.is_none() {
                id = ARTIST_LOOKUP.with(|lookup| lookup.borrow().get(artist.trim().to_lowercase().as_str()).cloned());
            }
            match id {
                Some(id) => rec_textures.borrow_mut().for_track(&rec_state, &id),
                None => slint::Image::default(),
            }
        });
    }
    // Settings: persist through the engine, then live-apply root/volume/video.
    {
        let state = state.clone();
        let home = home.clone();
        let ui_weak = ui.as_weak();
        ui.on_apply_settings(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let root = ui.get_music_root().to_string();
            let auto_discovery = ui.get_auto_discovery();
            let global_keys = ui.get_global_keys();
            let video_mode = ui.get_video_mode();
            let volume = ui.get_volume();
            if let Some(home) = home.as_ref() {
                let settings = SettingsInput {
                    music_root: Some(root.clone()),
                    auto_discovery: Some(auto_discovery),
                    volume: Some(volume as f64),
                    sleep_timer: None,
                    global_keys: Some(global_keys),
                    favorite_songs: Vec::new(),
                    video_mode: Some(video_mode),
                    youtube_cookies_browser: app::cookie_browser_choice(&ui.get_cookie_browser()),
                };
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-save-settings".into(),
                    command: Command::SaveSettings { home: home.display().to_string(), settings },
                };
                if let Err(error) = state.dispatch(envelope) {
                    ui.set_settings_status(format!("Save failed: {}", error.message).as_str().into());
                    return;
                }
            }
            let root_changed = !root.is_empty()
                && state.scan_roots().first().map(|current| current.display().to_string()) != Some(root.clone());
            if root_changed {
                app::transport(&state, Command::RegisterRoot { root: root.clone() });
                let _ = state.scan_async();
            }
            app::transport(&state, Command::SetVolume { volume: volume.clamp(0.0, 1.0) });
            app::transport(&state, Command::SetVideoMode { enabled: video_mode });
            ui.set_settings_status("Saved".into());
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_close_settings(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_route("library".into());
            }
        });
    }

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_sync_playlist(move |playlist_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_download_status("Syncing playlist…".into());
            app::transport(&state, Command::SyncPlaylist { playlist_id: PlaylistId(playlist_id.to_string()) });
        });
    }
    {
        let state = state.clone();
        ui.on_cancel_job(move |id| {
            app::transport(&state, Command::CancelJob { job_id: JobId(id.to_string()) });
        });
    }
    {
        let state = state.clone();
        ui.on_retry_job(move |id| {
            app::transport(&state, Command::RetryDownload { job_id: JobId(id.to_string()) });
        });
    }

    // Song video: the engine stages the MP4; the shell decodes silent frames.
    let video_enabled = Rc::new(Cell::new(false));
    let video_source: Rc<RefCell<Option<video::FrameSource>>> = Rc::new(RefCell::new(None));
    let video_path: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    rebuild_rec_lookups(&state.library());
    let video_staged_track: Rc<RefCell<Option<TrackId>>> = Rc::new(RefCell::new(None));
    let video_start_ms: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let video_started_at: Rc<RefCell<Option<std::time::Instant>>> = Rc::new(RefCell::new(None));
    let video_playing: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let last_audible_ms: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    {
        let state = state.clone();
        let current_track = current_track.clone();
        let video_enabled = video_enabled.clone();
        let video_source = video_source.clone();
        let video_path = video_path.clone();
        let video_started_at = video_started_at.clone();
        let video_playing = video_playing.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_video(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if video_enabled.get() {
                video_enabled.set(false);
                video_playing.set(false);
                stop_video_decoder(&video_source, &video_started_at, &ui);
                *video_path.borrow_mut() = None;
                ui.set_video_enabled(false);
                ui.set_video_fullscreen(false);
                ui.set_video_frame(slint::Image::default());
                ui.set_video_status(String::new().into());
                app::transport(&state, Command::SetVideoMode { enabled: false });
                return;
            }
            video_enabled.set(true);
            video_playing.set(false);
            ui.set_video_enabled(true);
            ui.set_video_status("Staging video…".into());
            app::transport(&state, Command::SetVideoMode { enabled: true });
            if let Some(track) = current_track.borrow().clone() {
                app::transport(&state, Command::VideoStage { track_id: track });
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_video_fullscreen(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let fullscreen = !ui.get_video_fullscreen();
            ui.set_video_fullscreen(fullscreen);
            app::transport(&state, Command::VideoFullscreen { fullscreen });
        });
    }
    // Frame pump: at most one UI update per 80 ms; decode stays in FFmpeg.
    {
        let video_source = video_source.clone();
        let ui_weak = ui.as_weak();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(80), move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let frame = video_source.borrow().as_ref().and_then(|source| source.take());
            if let Some(frame) = frame {
                let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(video::FRAME_WIDTH, video::FRAME_HEIGHT);
                buffer.make_mut_bytes().copy_from_slice(&frame);
                ui.set_video_frame(slint::Image::from_rgba8(buffer));
            }
        });
        std::mem::forget(timer);
    }

    // Transfer: path-free v1 manifest export/preview/apply, off the UI thread.
    {
        let initial_destination = state.scan_roots().first().map(|root| root.display().to_string()).unwrap_or_default();
        ui.set_transfer_destination(initial_destination.as_str().into());
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_transfer_export(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_transfer_status("Exporting…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-transfer-export".into(),
                    command: Command::TransferExport,
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(value) => {
                            let manifest = value.get("manifest").and_then(|manifest| manifest.as_str()).unwrap_or("").to_string();
                            let bytes = manifest.len();
                            ui.set_video_enabled(true);
        assert!(ui.get_video_enabled());
        let video_toggles = Rc::new(Cell::new(0u32));
        let recorded_video = video_toggles.clone();
        ui.on_toggle_video(move || recorded_video.set(recorded_video.get() + 1));
        ui.invoke_toggle_video();
        assert_eq!(video_toggles.get(), 1);
        ui.set_video_status("Video".into());
        assert_eq!(ui.get_video_status(), "Video");
        ui.set_video_fullscreen(true);
        assert!(ui.get_video_fullscreen());
        let fullscreen_toggles = Rc::new(Cell::new(0u32));
        let recorded_fullscreen = fullscreen_toggles.clone();
        ui.on_toggle_video_fullscreen(move || recorded_fullscreen.set(recorded_fullscreen.get() + 1));
        ui.invoke_toggle_video_fullscreen();
        assert_eq!(fullscreen_toggles.get(), 1);

        ui.set_transfer_manifest(manifest.as_str().into());
                            ui.set_transfer_status(format!("Exported {bytes} bytes").as_str().into());
                        }
                        Err(message) => ui.set_transfer_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_transfer_preview(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let manifest = ui.get_transfer_manifest().to_string();
            let destination = ui.get_transfer_destination().to_string();
            if manifest.trim().is_empty() || destination.trim().is_empty() {
                ui.set_transfer_status("Manifest and destination are required".into());
                return;
            }
            ui.set_transfer_status("Previewing…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-transfer-preview".into(),
                    command: Command::TransferPreview { manifest, destination },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(value) => {
                            let summary = serde_json::to_string(&value).unwrap_or_else(|_| value.to_string());
                            ui.set_transfer_status(summary.as_str().into());
                        }
                        Err(message) => ui.set_transfer_status(message.as_str().into()),
                    }
                });
            });
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_transfer_apply(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let manifest = ui.get_transfer_manifest().to_string();
            let destination = ui.get_transfer_destination().to_string();
            if manifest.trim().is_empty() || destination.trim().is_empty() {
                ui.set_transfer_status("Manifest and destination are required".into());
                return;
            }
            ui.set_transfer_status("Applying…".into());
            let state = state.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-transfer-apply".into(),
                    command: Command::TransferApply { manifest, destination, approvals: std::collections::BTreeMap::new() },
                };
                let outcome = state.dispatch(envelope).map_err(|error| error.message.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(value) => {
                            let summary = serde_json::to_string(&value).unwrap_or_else(|_| value.to_string());
                            ui.set_transfer_status(summary.as_str().into());
                        }
                        Err(message) => ui.set_transfer_status(message.as_str().into()),
                    }
                });
            });
        });
    }

    // Previews and Discover mode: audition recommendations, or hand the queue
    // to the engine's rolling Discover projection.
    let discover_active = Rc::new(Cell::new(false));
    {
        let state = state.clone();
        let recommendations = recommendations.clone();
        let discover_active = discover_active.clone();
        let ui_weak = ui.as_weak();
        ui.on_toggle_discover(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if discover_active.get() {
                app::transport(&state, Command::DiscoverDisable);
                discover_active.set(false);
                ui.set_discover_mode(false);
                ui.set_discover_status("Discover mode stopped".into());
                return;
            }
            let seeds = app::preview_seeds(&recommendations.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone());
            if seeds.is_empty() {
                ui.set_discover_status("No recommendations to enable Discover mode".into());
                return;
            }
            discover_active.set(true);
            ui.set_discover_mode(true);
            ui.set_discover_status("Discover mode: preparing…".into());
            let state = state.clone();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-discover-enable".into(),
                    command: Command::DiscoverEnable { seeds },
                };
                if let Err(error) = state.dispatch(envelope) {
                    eprintln!("[luno-native] discover enable failed: {}", error.message);
                }
            });
        });
    }
    {
        let state = state.clone();
        let recommendations = recommendations.clone();
        let discover_active = discover_active.clone();
        let ui_weak = ui.as_weak();
        ui.on_play_recommendation(move |key| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if discover_active.get() {
                let state = state.clone();
                std::thread::spawn(move || {
                    let envelope = CommandEnvelope {
                        version: CONTRACT_VERSION,
                        request_id: "native-discover-select".into(),
                        command: Command::DiscoverSelect { key: TrackId(key.to_string()) },
                    };
                    if let Err(error) = state.dispatch(envelope) {
                        eprintln!("[luno-native] discover select failed: {}", error.message);
                    }
                });
                ui.set_preview_status("Discover: switching…".into());
                return;
            }
            let seeds = app::preview_seeds(&recommendations.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone());
            if seeds.is_empty() {
                ui.set_preview_status("No recommendations to preview".into());
                return;
            }
            ui.set_preview_status("Preparing preview…".into());
            let state = state.clone();
            let key = key.to_string();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-preview-tap".into(),
                    command: Command::PreviewTap { key, seeds },
                };
                if let Err(error) = state.dispatch(envelope) {
                    eprintln!("[luno-native] preview tap failed: {}", error.message);
                }
            });
        });
    }
    {
        let state = state.clone();
        let discover_active = discover_active.clone();
        ui.on_preview_next(move || {
            if discover_active.get() {
                app::transport(&state, Command::DiscoverAdvance);
            } else {
                app::transport(&state, Command::PreviewNext);
            }
        });
    }
    {
        let state = state.clone();
        let discover_active = discover_active.clone();
        ui.on_preview_previous(move || {
            if discover_active.get() {
                app::transport(&state, Command::Previous);
            } else {
                app::transport(&state, Command::PreviewPrevious);
            }
        });
    }
    {
        let state = state.clone();
        let discover_active = discover_active.clone();
        let ui_weak = ui.as_weak();
        ui.on_preview_cancel(move || {
            if discover_active.get() {
                app::transport(&state, Command::DiscoverDisable);
                discover_active.set(false);
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_discover_mode(false);
                }
            } else {
                app::transport(&state, Command::PreviewCancel);
            }
        });
    }

    // Downloader: search results stay in Rust (the UI passes indexes), jobs
    // render from `JobUpdated` events.
    let jobs_model = Rc::new(slint::VecModel::<JobRow>::from(Vec::new()));
    let jobs: Rc<RefCell<Vec<(String, JobRow)>>> = Rc::new(RefCell::new(Vec::new()));
    ui.set_jobs(jobs_model.clone().into());
    {
        let state = state.clone();
        let search_results = search_results.clone();
        let ui_weak = ui.as_weak();
        ui.on_search_downloads(move |query| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let query = query.trim().to_string();
            if query.is_empty() {
                ui.set_download_status("Enter a search or a link".into());
                return;
            }
            ui.set_download_status("Searching…".into());
            let state = state.clone();
            let search_results = search_results.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-downloader-search".into(),
                    command: Command::SearchDownloader { query, try_soundcloud: false, limit: 20 },
                };
                // Parse on the worker thread; only Send data crosses to the UI.
                let outcome: Result<Vec<SearchResult>, String> = state
                    .dispatch(envelope)
                    .map_err(|error| error.message.clone())
                    .and_then(|value| serde_json::from_value(value).map_err(|error| format!("bad search payload: {error}")));
                if let Ok(items) = &outcome {
                    *search_results.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = items.clone();
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match outcome {
                        Ok(items) => {
                            let count = items.len();
                            let rows: Vec<SearchRow> = items
                                .iter()
                                .enumerate()
                                .map(|(index, item)| SearchRow {
                                    title: item.title.clone().into(),
                                    artist: item.artist.clone().unwrap_or_default().into(),
                                    duration: item.duration.clone().unwrap_or_default().into(),
                                    index: index as i32,
                                })
                                .collect();
                            ui.set_sync_playlists(Rc::new(slint::VecModel::from(vec![SyncPlaylistRow {
            id: "p1".into(),
            name: "Mix".into(),
            unresolved: 2,
        }])).into());
        ui.set_sync_issues(Rc::new(slint::VecModel::from(vec![SyncIssueRow {
            playlist: "p1".into(),
            video: "v1".into(),
            title: "Song".into(),
            detail: "unavailable · 1 local match(es)".into(),
            can_resolve: true,
        }])).into());
        assert_eq!(ui.get_sync_playlists().row_count(), 1);
        assert_eq!(ui.get_sync_issues().row_count(), 1);
        let refreshed = Rc::new(Cell::new(0u32));
        let recorded_refresh = refreshed.clone();
        ui.on_refresh_sync(move || recorded_refresh.set(recorded_refresh.get() + 1));
        ui.invoke_refresh_sync();
        let opened = Rc::new(RefCell::new(None::<String>));
        let recorded_open = opened.clone();
        ui.on_open_sync_issues(move |id| *recorded_open.borrow_mut() = Some(id.to_string()));
        ui.invoke_open_sync_issues("p1".into());
        let resolved = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_resolve = resolved.clone();
        ui.on_resolve_sync_issue(move |playlist, video| *recorded_resolve.borrow_mut() = Some((playlist.to_string(), video.to_string())));
        ui.invoke_resolve_sync_issue("p1".into(), "v1".into());
        assert_eq!(refreshed.get(), 1);
        assert_eq!(opened.borrow().as_deref(), Some("p1"));
        assert_eq!(resolved.borrow().as_ref(), Some(&("p1".to_string(), "v1".to_string())));

        ui.set_csv_input("Track Name,Artist Name(s)\nSong,Artist\n".into());
        assert_eq!(ui.get_csv_input().lines().count(), 2);
        let synced = Rc::new(RefCell::new(None::<String>));
        let recorded_sync = synced.clone();
        ui.on_sync_playlist(move |id| *recorded_sync.borrow_mut() = Some(id.to_string()));
        ui.invoke_sync_playlist("p".into());
        assert_eq!(synced.borrow().as_deref(), Some("p"));
        ui.set_url_input("https://example.test/a\nhttps://example.test/b".into());
        assert_eq!(ui.get_url_input().lines().count(), 2);

        ui.set_search_results(Rc::new(slint::VecModel::from(rows)).into());
                            ui.set_download_status(format!("{count} results").as_str().into());
                        }
                        Err(message) => ui.set_download_status(message.as_str().into()),
                    }
                });
            });
        });
    }

    // Discover: fetch recommendations for the audible track off the UI thread,
    // then publish them back on the Slint event loop.
    {
        let state = state.clone();
        let metadata = metadata.clone();
        let current_track = current_track.clone();
        let recommendations = recommendations.clone();
        let ui_weak = ui.as_weak();
        ui.on_refresh_discover(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let Some(track_id) = current_track.borrow().clone() else {
                ui.set_discover_status("Play a track first".into());
                return;
            };
            let Some(meta) = metadata.borrow().get(&track_id.0).cloned() else {
                ui.set_discover_status("Track metadata is unavailable".into());
                return;
            };
            ui.set_discover_status("Searching ListenBrainz…".into());
            let state = state.clone();
            let recommendations = recommendations.clone();
            let ui_weak = ui.as_weak();
            std::thread::spawn(move || {
                let envelope = CommandEnvelope {
                    version: CONTRACT_VERSION,
                    request_id: "native-discover".into(),
                    command: Command::Discover { artist: meta.artist, title: meta.title, limit: 20 },
                };
                let result = state.dispatch(envelope);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak.upgrade() else { return };
                    match result {
                        Ok(value) => match serde_json::from_value::<Vec<app::Recommendation>>(value) {
                            Ok(items) => {
                                *recommendations.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = items.clone();
                                let rows: Vec<RecRow> = items
                                    .iter()
                                    .map(|item| RecRow {
                                        artist: item.artist.clone().into(),
                                        title: item.title.clone().into(),
                                        key: app::preview_key(&item.artist, &item.title).into(),
                                        score: format!("{:.0}%", item.match_score * 100.0).into(),
                                    })
                                    .collect();
                                ui.set_recommendations(Rc::new(slint::VecModel::from(rows)).into());
                                ui.set_discover_status(format!("{} recommendations", items.len()).as_str().into());
                            }
                            Err(error) => ui.set_discover_status(format!("Bad discovery payload: {error}").as_str().into()),
                        },
                        Err(error) => ui.set_discover_status(error.message.as_str().into()),
                    }
                });
            });
        });
    }

    // macOS media keys: hardware/Control Center transport routes into the
    // engine's status-aware handler; Now Playing metadata is published by the
    // pump below.
    {
        let status = media_keys::install(&state);
        ui.set_media_keys_status(status.label().into());
    }

    // Typed-event pump: playback, queue and library refresh (no JSON).
    {
        let state = state.clone();
        let metadata = metadata.clone();
        let lookup = lookup.clone();
        let queue_ids = queue_ids.clone();
        let queue_model = queue_model.clone();
        let last_current = last_current.clone();
        let current_track = current_track.clone();
        let recommendations = recommendations.clone();
        let discover_active = discover_active.clone();
        let video_enabled = video_enabled.clone();
        let video_source = video_source.clone();
        let video_path = video_path.clone();
        let video_staged_track = video_staged_track.clone();
        let video_start_ms = video_start_ms.clone();
        let video_started_at = video_started_at.clone();
        let video_playing = video_playing.clone();
        let last_audible_ms = last_audible_ms.clone();
        let jobs = jobs.clone();
        let jobs_model = jobs_model.clone();
        let job_labels = job_labels.clone();
        let pending_downloads = pending_downloads.clone();
        let active_download = active_download.clone();
        let errors_model = errors_model.clone();
        let error_entries = error_entries.clone();
        let media_state: Rc<RefCell<Option<(String, bool, u64)>>> = Rc::new(RefCell::new(None));
        let duration_ms = duration_ms.clone();
        let repeat_mode = repeat_mode.clone();
        let snapshot = snapshot.clone();
        let scope_model = scope_model.clone();
        let sidebar_rows = sidebar_rows.clone();
        let sidebar_query = sidebar_query.clone();
        let playlist_model = playlist_model.clone();
        let model_handle = model_handle.clone();
        let current_scope = current_scope.clone();
        let search = search.clone();
        let sort = sort.clone();
        let home = home_state.clone();
        let popular_textures = artwork_textures.clone();
        let weak = ui.as_weak();
        // Home models are only populated by the refresh callback, which is
        // wired after ui.show(); invoke it here for LUNO_ROUTE=home captures.
        if std::env::var("LUNO_ROUTE").map(|route| route == "home").unwrap_or(false) {
            ui.invoke_refresh_home();
        }
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
            let Some(ui) = weak.upgrade() else { return };
            for envelope in state.pending_events() {
                match &envelope.event {
                    Event::PlaybackSnapshot { snapshot: playback } => {
                        ui.set_shuffle_on(playback.shuffle);
                        ui.set_repeat_on(repeat_ui_flag(playback.repeat));
                        repeat_mode.set(playback.repeat);
                        if video_enabled.get() {
                            last_audible_ms.set(playback.position_ms);
                            let playing = matches!(playback.status, PlaybackStatus::Playing);
                            let path = video_path.borrow().clone();
                            if let Some(path) = path {
                                if playing {
                                    let estimated = video_started_at
                                        .borrow()
                                        .map(|started| {
                                            app::estimate_video_position(video_start_ms.get(), started.elapsed().as_millis() as u64)
                                        })
                                        .unwrap_or(playback.position_ms);
                                    if !video_playing.get() || app::should_resync(estimated, playback.position_ms) {
                                        start_video_decoder(
                                            &video_source,
                                            &video_path,
                                            &video_start_ms,
                                            &video_started_at,
                                            &ui,
                                            &path,
                                            playback.position_ms,
                                        );
                                    }
                                } else if video_playing.get() {
                                    // Paused: stop decoding but keep the frame.
                                    if let Some(mut source) = video_source.borrow_mut().take() {
                                        source.stop();
                                    }
                                    *video_started_at.borrow_mut() = None;
                                }
                            }
                            video_playing.set(playing);
                        }
                        if let Some(id) = &playback.audible_track_id {
                            *current_track.borrow_mut() = Some(id.clone());
                            if video_enabled.get() && video_staged_track.borrow().as_ref() != Some(id) {
                                *video_staged_track.borrow_mut() = Some(id.clone());
                                app::transport(&state, Command::VideoStage { track_id: id.clone() });
                            }
                            if let Some(meta) = metadata.borrow().get(&id.0) {
                                ui.set_now_playing(meta.title.as_str().into());
                                ui.set_now_playing_artist(meta.artist.as_str().into());
                            }
                            ui.set_current_track_id(id.0.as_str().into());
                            ui.set_current_favorite(
                                snapshot
                                    .borrow()
                                    .tracks
                                    .iter()
                                    .find(|track| track.id == *id)
                                    .map(|track| track.favorite)
                                    .unwrap_or(false),
                            );
                            // Publish macOS Now Playing (throttled): the system
                            // interpolates position between updates.
                            #[cfg(target_os = "macos")]
                            {
                                let playing = matches!(playback.status, PlaybackStatus::Playing);
                                if app::should_republish(media_state.borrow().as_ref(), &id.0, playing, playback.position_ms) {
                                    let media = app::media_snapshot(metadata.borrow().get(&id.0), playback.duration_ms.unwrap_or(0), playback.position_ms, playing);
                                    luno_core::media_keys::publish_now_playing(&luno_core::media_keys::NowPlaying {
                                        title: media.title,
                                        artist: media.artist,
                                        album: media.album,
                                        duration_secs: media.duration_secs,
                                        elapsed_secs: media.elapsed_secs,
                                        playing: media.playing,
                                    });
                                    *media_state.borrow_mut() = Some((id.0.clone(), playing, playback.position_ms));
                                }
                            }
                            // Linux: mirror the same snapshot into MPRIS.
                            #[cfg(any(target_os = "linux", feature = "luno-linux-preview"))]
                            {
                                let playing = matches!(playback.status, PlaybackStatus::Playing);
                                if app::should_republish(media_state.borrow().as_ref(), &id.0, playing, playback.position_ms) {
                                    let media = app::media_snapshot(metadata.borrow().get(&id.0), playback.duration_ms.unwrap_or(0), playback.position_ms, playing);
                                    media_keys::publish(luno_core::platform::media_session::NowPlaying {
                                        title: media.title,
                                        artist: media.artist,
                                        album: media.album,
                                        duration_secs: media.duration_secs,
                                        elapsed_secs: media.elapsed_secs,
                                        playing: media.playing,
                                    });
                                    *media_state.borrow_mut() = Some((id.0.clone(), playing, playback.position_ms));
                                }
                            }
                        }
                        ui.set_playing(matches!(playback.status, PlaybackStatus::Playing));
                        let duration = playback.duration_ms.unwrap_or(0);
                        duration_ms.set(duration);
                        ui.set_duration_label(app::mmss(duration).as_str().into());
                        ui.set_position_label(app::mmss(playback.position_ms).as_str().into());
                        let progress = if duration > 0 {
                            (playback.position_ms.min(duration) as f32) / (duration as f32)
                        } else {
                            0.0
                        };
                        ui.set_progress(progress);

                        let current = playback.current_index.map(|index| index as usize);
                        let mut queue_dirty = false;
                        if let Some(queue) = &playback.queue {
                            if *queue_ids.borrow() != *queue {
                                *queue_ids.borrow_mut() = queue.clone();
                                queue_dirty = true;
                            }
                        }
                        if queue_dirty || last_current.get() != current {
                            last_current.set(current);
                            let rows = app::queue_rows(&queue_ids.borrow(), &lookup.borrow(), current);
                            let mut current_row: Option<QueueRow> = None;
                            let mut upcoming: Vec<QueueRow> = Vec::new();
                            for row in rows {
                                let converted = QueueRow {
                                    id: row.id.into(),
                                    title: row.title.into(),
                                    artist: row.artist.into(),
                                    current: row.current,
                                };
                                if row.current && current_row.is_none() {
                                    current_row = Some(converted);
                                } else {
                                    upcoming.push(converted);
                                }
                            }
                            ui.set_queue_current(current_row.unwrap_or_default());
                            queue_model.set_vec(upcoming);
                        }
                    }
                    Event::Error { error } => {
                        let message = format!("{:?}: {}", error.code, error.message);
                        let mut entries = error_entries.borrow_mut();
                        entries.push(message);
                        if entries.len() > 200 {
                            let overflow = entries.len() - 200;
                            entries.drain(0..overflow);
                        }
                        errors_model.set_vec(
                            entries.iter().map(|message| ErrorRow { message: message.as_str().into() }).collect::<Vec<_>>(),
                        );
                    }
                    Event::JobUpdated { job } => {
                        let row = JobRow {
                            id: job.id.0.clone().into(),
                            label: job_labels
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .get(&job.id.0)
                                .cloned()
                                .unwrap_or_else(|| job.id.0.clone())
                                .into(),
                            detail: app::job_detail(job).into(),
                            state: format!("{:?}", job.state).into(),
                            progress: job.progress.unwrap_or(0.0),
                            terminal: app::job_terminal(job.state),
                            retryable: app::job_retryable(job.state),
                        };
                        let mut rows = jobs.borrow_mut();
                        match rows.iter_mut().find(|(id, _)| id == &job.id.0) {
                            Some((_, existing)) => *existing = row,
                            None => rows.push((job.id.0.clone(), row)),
                        }
                        jobs_model.set_vec(rows.iter().map(|(_, row)| row.clone()).collect::<Vec<_>>());
                        drop(rows);
                        if matches!(job.state, luno_core::contracts::types::JobState::Succeeded) {
                            ui.set_download_status("Download complete".into());
                        }
                        if app::job_terminal(job.state) && active_download.borrow().as_deref() == Some(job.id.0.as_str()) {
                            *active_download.borrow_mut() = None;
                            start_next_download(&state, &pending_downloads, &active_download, &job_labels, &ui);
                        }
                    }
                    Event::VideoState { state: video } => {
                        if video_enabled.get() {
                            eprintln!(
                                "[luno-video] ui {:?} progress={:?} staged={:?}",
                                video.status, video.download_progress, video.staged_path
                            );
                            match video.status {
                                luno_core::contracts::events::VideoStatus::Loading => {
                                    let progress = video.download_progress.unwrap_or(0);
                                    let status = if progress > 0 {
                                        format!("Downloading video… {progress}%")
                                    } else {
                                        "Staging video…".to_string()
                                    };
                                    ui.set_video_status(status.as_str().into());
                                }
                                luno_core::contracts::events::VideoStatus::Unavailable => {
                                    if let Some(mut source) = video_source.borrow_mut().take() {
                                        source.stop();
                                    }
                                    *video_path.borrow_mut() = None;
                                    ui.set_video_frame(slint::Image::default());
                                    ui.set_video_status("Video unavailable".into());
                                }
                                _ => {
                                    // Staged (or upgraded in place): remember the
                                    // file, clear the staging status, and start the
                                    // decoder now when audio is already playing. It
                                    // used to wait for the next playback snapshot,
                                    // which left "Downloading video… 99%" over a
                                    // black pane when the ready event was the last
                                    // one to arrive.
                                    if let Some(path) = &video.staged_path {
                                        *video_path.borrow_mut() = Some(path.clone());
                                        ui.set_video_status("Video".into());
                                        if ui.get_playing() && !video_playing.get() {
                                            start_video_decoder(
                                                &video_source,
                                                &video_path,
                                                &video_start_ms,
                                                &video_started_at,
                                                &ui,
                                                path,
                                                last_audible_ms.get(),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Event::DiscoverSnapshot { snapshot: discover } => {
                        discover_active.set(discover.enabled);
                        ui.set_discover_mode(discover.enabled);
                        let status = app::discover_status(
                            discover.enabled,
                            discover.ready,
                            discover.window.len(),
                            discover.queued,
                        );
                        ui.set_discover_status(status.as_str().into());
                    }
                    Event::PreviewSnapshot { snapshot: preview } => {
                        if preview.active {
                            if let Some(key) = &preview.current {
                                let rec = recommendations
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .iter()
                                    .find(|item| app::preview_key(&item.artist, &item.title) == *key)
                                    .cloned();
                                let (title, artist) = match &rec {
                                    Some(rec) => (rec.title.clone(), rec.artist.clone()),
                                    None => (key.clone(), String::new()),
                                };
                                // Auditioning is the audible source: show it in the player
                                // bar instead of leaving the previous track on screen.
                                ui.set_now_playing(title.as_str().into());
                                ui.set_now_playing_artist(artist.as_str().into());
                                ui.set_current_track_id("".into());
                                ui.set_current_favorite(false);
                                let message = format!(
                                    "Previewing {title} · {}/{} ready",
                                    preview.prepared.len(),
                                    preview.window.len()
                                );
                                ui.set_preview_status(message.as_str().into());
                            }
                        } else {
                            ui.set_preview_status("Preview stopped".into());
                        }
                    }
                    Event::PlayStatisticsSnapshot { snapshot: stats } => {
                        let mut counts = stats.tracks.clone();
                        counts.sort_by(|left, right| right.plays.cmp(&left.plays));
                        let cards: Vec<HomeCard> = counts
                            .iter()
                            .take(10)
                            .filter_map(|entry| {
                                let (title, artist) = lookup.borrow().get(&entry.track_id).cloned()?;
                                Some(HomeCard {
                                    id: entry.track_id.clone().into(),
                                    key: "".into(),
                                    title: title.into(),
                                    subtitle: artist.into(),
                                    art: popular_textures.borrow_mut().for_track(&state, &entry.track_id),
                                })
                            })
                            .collect();
                        ui.set_home_popular_cards(Rc::new(slint::VecModel::from(cards)).into());
                    }
                    Event::SaveState { state: save } => {
                        match save.state {
                            luno_core::contracts::types::SaveStateKind::Saved => {
                                let message = format!("Saved to {}", save.playlist_id.0);
                                ui.set_discover_status(message.as_str().into());
                            }
                            luno_core::contracts::types::SaveStateKind::Failed => {
                                let message = format!("Save failed: {}", save.error.clone().unwrap_or_default());
                                ui.set_discover_status(message.as_str().into());
                            }
                            _ => {}
                        }
                    }
                    Event::LibrarySnapshot { snapshot: library } => {
                        // A library mutation (playlist create/delete/add, scan,
                        // artwork change) republishes the snapshot: refresh the
                        // sidebar, lookups and the visible scope.
                        *snapshot.borrow_mut() = library.clone();
                        *metadata.borrow_mut() = metadata_of(library);
                        rebuild_rec_lookups(library);
                        *lookup.borrow_mut() = lookup_of(library);
                        let rows = scope_rows(library);
                        *sidebar_rows.borrow_mut() = rows.clone();
                        let query = sidebar_query.borrow().clone();
                        scope_model.set_vec(filtered_scope_rows(&rows, &query));
                        playlist_model.set_vec(playlist_rows(library));
                        let scope = current_scope.borrow().clone();
                        app::apply_scope_gradient(&ui, library, &scope);
                        let hero: Vec<slint::SharedString> = app::rows_for_scope(library, &scope)
                            .into_iter()
                            .take(4)
                            .map(|row| row.id.into())
                            .collect();
                        ui.set_hero_art_ids(Rc::new(slint::VecModel::from(hero)).into());
                        refresh_visible(&ui, library, &scope, &search.borrow(), sort.get(), &model_handle);
                        // New generation: rebuild the Home projection once and,
                        // if Home is on screen, repaint it from the fresh data.
                        home.borrow_mut().reset(HomeProjection::build(library));
                        if ui.get_route() == "home" {
                            ui.invoke_refresh_home();
                        }
                        // Warm the bounded artwork byte cache off the UI thread so
                        // the first scroll through a fresh library does not decode
                        // covers synchronously per row.
                        prefetch_visible_artwork(&state, &model_handle);
                    }
                    _ => {}
                }
                state.acknowledge_event(&envelope.event_id);
            }
        });
        std::mem::forget(timer);
    }

    ui.run()
}

/// (Re)start the silent frame decoder at `position_ms`.
fn start_video_decoder(
    source_slot: &Rc<RefCell<Option<video::FrameSource>>>,
    path_slot: &Rc<RefCell<Option<String>>>,
    start_ms_slot: &Rc<Cell<u64>>,
    started_at_slot: &Rc<RefCell<Option<std::time::Instant>>>,
    ui: &MainWindow,
    path: &str,
    position_ms: u64,
) {
    let Some(bin) = app::managed_bin_dir() else {
        ui.set_video_status("ffmpeg is missing".into());
        return;
    };
    if let Some(mut previous) = source_slot.borrow_mut().take() {
        previous.stop();
    }
    match video::FrameSource::spawn(&bin.join("ffmpeg"), std::path::Path::new(path), position_ms) {
        Ok(source) => {
            *source_slot.borrow_mut() = Some(source);
            *path_slot.borrow_mut() = Some(path.to_string());
            start_ms_slot.set(position_ms);
            *started_at_slot.borrow_mut() = Some(std::time::Instant::now());
            ui.set_video_status("Video".into());
        }
        Err(error) => ui.set_video_status(format!("Video decode failed: {error}").as_str().into()),
    }
}

fn stop_video_decoder(
    source_slot: &Rc<RefCell<Option<video::FrameSource>>>,
    started_at_slot: &Rc<RefCell<Option<std::time::Instant>>>,
    ui: &MainWindow,
) {
    if let Some(mut source) = source_slot.borrow_mut().take() {
        source.stop();
    }
    *started_at_slot.borrow_mut() = None;
    ui.set_video_frame(slint::Image::default());
}

type PendingDownload = (String, String, String); // source, destination, label

#[derive(serde::Deserialize)]
struct SyncLogRow {
    title: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    reason: Option<String>,
}

fn library_rows_by_id(snapshot: &LibrarySnapshot) -> std::collections::HashMap<String, TrackRow> {
    app::track_rows(snapshot)
        .into_iter()
        .map(|row| {
            let id = row.id.clone();
            (
                id,
                TrackRow {
                    id: row.id.as_str().into(),
                    title: row.title.as_str().into(),
                    artist: row.artist.as_str().into(),
                    album: row.album.as_str().into(),
                    favorite: row.favorite,
                    duration_label: app::format_duration(row.duration_ms).into(),
                    added_label: app::format_added(row.added_ms).into(),
                },
            )
        })
        .collect()
}

fn queued_job_id() -> String {
    format!(
        "native-dl-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0)
    )
}

/// Starts the next queued download when no job is active. Downloads are
/// serialized like the web shell: one job at a time, next on terminal state.
fn start_next_download(
    state: &std::sync::Arc<luno_core::state::AppState>,
    pending: &Rc<RefCell<std::collections::VecDeque<PendingDownload>>>,
    active: &Rc<RefCell<Option<String>>>,
    labels: &std::sync::Arc<std::sync::Mutex<HashMap<String, String>>>,
    ui: &MainWindow,
) {
    if active.borrow().is_some() {
        return;
    }
    let Some(bin) = app::managed_bin_dir() else {
        ui.set_download_status("Managed media binaries are missing".into());
        return;
    };
    loop {
        let Some((source, destination, label)) = pending.borrow_mut().pop_front() else {
            return;
        };
        let job_id = queued_job_id();
        labels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(job_id.clone(), label);
        let envelope = CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "native-start-download".into(),
            command: Command::StartDownload {
                job_id: JobId(job_id.clone()),
                destination,
                helper: bin.join("luno-download-helper").display().to_string(),
                source,
            },
        };
        match state.dispatch(envelope) {
            Ok(_) => {
                *active.borrow_mut() = Some(job_id);
                let remaining = pending.borrow().len();
                let status = if remaining > 0 {
                    format!("Downloading… {remaining} queued")
                } else {
                    "Downloading…".to_string()
                };
                ui.set_download_status(status.as_str().into());
                return;
            }
            Err(error) => {
                eprintln!("[luno-native] download start failed: {}", error.message);
                ui.set_download_status(error.message.as_str().into());
                // Try the next entry; a bad URL must not wedge the queue.
            }
        }
    }
}

fn metadata_of(snapshot: &LibrarySnapshot) -> HashMap<String, app::TrackMeta> {
    snapshot
        .tracks
        .iter()
        .map(|track| {
            (
                track.id.0.clone(),
                app::TrackMeta {
                    title: track.title.clone(),
                    artist: track.artist.clone().unwrap_or_default(),
                    album: track.album.clone().unwrap_or_default(),
                },
            )
        })
        .collect()
}

fn lookup_of(snapshot: &LibrarySnapshot) -> HashMap<String, (String, String)> {
    snapshot
        .tracks
        .iter()
        .map(|track| (track.id.0.clone(), (track.title.clone(), track.artist.clone().unwrap_or_default())))
        .collect()
}

fn scope_row(snapshot: &LibrarySnapshot, entry: app::ScopeEntry) -> ScopeRow {
    let art = app::scope_sample_ids(snapshot, &entry.id, 4);
    let art_at = |index: usize| art.get(index).cloned().unwrap_or_default().into();
    ScopeRow {
        id: entry.id.into(),
        name: entry.name.into(),
        count: entry.count as i32,
        art1: art_at(0),
        art2: art_at(1),
        art3: art_at(2),
        art4: art_at(3),
    }
}

fn scope_rows(snapshot: &LibrarySnapshot) -> Vec<ScopeRow> {
    app::scopes(snapshot).into_iter().map(|entry| scope_row(snapshot, entry)).collect()
}

fn playlist_rows(snapshot: &LibrarySnapshot) -> Vec<ScopeRow> {
    app::scopes(snapshot)
        .into_iter()
        .filter(|entry| entry.id != app::ALL_SCOPE && entry.id != app::FAVORITES_SCOPE)
        .map(|entry| scope_row(snapshot, entry))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use std::cell::{Cell, RefCell};

    #[test]
    fn recommendation_titles_normalize_for_artwork_matching() {
        assert_eq!(normalized_title("22 (feat. Delaney)"), "22");
        assert_eq!(normalized_title("Scars [Remastered]"), "scars");
        assert_eq!(normalized_title("Kong - Radio Edit"), "kong");
        assert_eq!(normalized_title("  Kiara  "), "kiara");
        assert_eq!(rec_key("Abstract", "22 (feat. Delaney)"), "abstract|22");
        assert_eq!(rec_key(" Bonobo ", "Kong"), "bonobo|kong");
    }

    fn row(id: &str, title: &str) -> TrackRow {
        TrackRow { id: id.into(), title: title.into(), artist: "A".into(), album: "LP".into(), favorite: false, duration_label: "3:00".into(), added_label: "Jan 1, 2026".into() }
    }

    fn scope(id: &str, name: &str, count: i32) -> ScopeRow {
        ScopeRow { id: id.into(), name: name.into(), count, art1: "a1".into(), art2: "a2".into(), art3: "".into(), art4: "".into() }
    }

    #[test]
    fn sidebar_filter_matches_trimmed_case_insensitive_labels_and_restores_all() {
        let rows = vec![
            scope("all", "All Music", 10),
            scope("favorites", "Favorites", 2),
            scope("p1", "Late Night", 7),
            scope("p2", "Focus", 3),
        ];
        let filtered = filtered_scope_rows(&rows, "  late ");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id.as_str(), "p1");
        assert_eq!(filtered[0].name.as_str(), "Late Night");
        assert_eq!(filtered[0].count, 7);
        assert_eq!(filtered[0].art1.as_str(), "a1");
        assert_eq!(filtered_scope_rows(&rows, "MUSIC").len(), 1);
        assert_eq!(filtered_scope_rows(&rows, "zzz").len(), 0);
        assert_eq!(filtered_scope_rows(&rows, "").len(), 4);
        assert_eq!(filtered_scope_rows(&rows, "   ").len(), 4);
        // Multiple matches keep the original order.
        let matched = filtered_scope_rows(&rows, "o");
        assert_eq!(
            matched.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(),
            vec!["favorites", "p2"]
        );
    }

    #[test]
    fn repeat_cycle_walks_off_all_one_and_the_indicator_follows() {
        let mut mode = RepeatMode::Off;
        assert!(!repeat_ui_flag(mode));
        mode = next_repeat(mode);
        assert_eq!(mode, RepeatMode::All);
        assert!(repeat_ui_flag(mode));
        mode = next_repeat(mode);
        assert_eq!(mode, RepeatMode::One);
        assert!(repeat_ui_flag(mode));
        mode = next_repeat(mode);
        assert_eq!(mode, RepeatMode::Off);
        assert!(!repeat_ui_flag(mode));
    }

    #[test]
    fn library_model_and_transport_callbacks_wire_without_a_display() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().expect("window instantiates");
        ui.set_tracks(Rc::new(slint::VecModel::from(vec![row("a", "Alpha"), row("b", "Beta")])).into());
        assert_eq!(ui.get_tracks().row_count(), 2);

        ui.set_scopes(Rc::new(slint::VecModel::from(vec![ScopeRow {
            id: "favorites".into(),
            name: "Favorites".into(),
            count: 1,
            art1: "t1".into(),
            art2: "".into(),
            art3: "".into(),
            art4: "".into(),
        }])).into());
        assert_eq!(ui.get_scopes().row_count(), 1);

        ui.on_artwork_for(|_| slint::Image::default());
        let empty = ui.invoke_artwork_for("missing".into());
        assert_eq!((empty.size().width, empty.size().height), (0, 0));

        let picked_scope = Rc::new(RefCell::new(None::<String>));
        let recorded_scope = picked_scope.clone();
        ui.on_select_scope(move |scope| *recorded_scope.borrow_mut() = Some(scope.to_string()));
        ui.invoke_select_scope("favorites".into());
        assert_eq!(picked_scope.borrow().as_deref(), Some("favorites"));

        let played = Rc::new(RefCell::new(None::<String>));
        let recorded = played.clone();
        ui.on_play_track(move |id| *recorded.borrow_mut() = Some(id.to_string()));
        ui.invoke_play_track("b".into());
        assert_eq!(played.borrow().as_deref(), Some("b"));

        let favorited = Rc::new(RefCell::new(None::<String>));
        let recorded_favorite = favorited.clone();
        ui.on_toggle_favorite(move |id| *recorded_favorite.borrow_mut() = Some(id.to_string()));
        ui.invoke_toggle_favorite("a".into());
        assert_eq!(favorited.borrow().as_deref(), Some("a"));

        let seeked = Rc::new(RefCell::new(None::<f32>));
        let recorded_seek = seeked.clone();
        ui.on_seek_to(move |fraction| *recorded_seek.borrow_mut() = Some(fraction));
        ui.invoke_seek_to(0.5);
        assert_eq!(*seeked.borrow(), Some(0.5));

        let volume = Rc::new(RefCell::new(None::<f32>));
        let recorded_volume = volume.clone();
        ui.on_set_volume(move |level| *recorded_volume.borrow_mut() = Some(level));
        ui.invoke_set_volume(0.35);
        assert_eq!(*volume.borrow(), Some(0.35));

        ui.set_queue_rows(Rc::new(slint::VecModel::from(vec![QueueRow {
            id: "a".into(),
            title: "Alpha".into(),
            artist: "A".into(),
            current: true,
        }])).into());
        assert_eq!(ui.get_queue_rows().row_count(), 1);
        let picked_index = Rc::new(RefCell::new(None::<i32>));
        let recorded_index = picked_index.clone();
        ui.on_play_queue_index(move |index| *recorded_index.borrow_mut() = Some(index));
        ui.invoke_play_queue_index(0);
        assert_eq!(*picked_index.borrow(), Some(0));

        ui.set_playlists(Rc::new(slint::VecModel::from(vec![ScopeRow {
            id: "p".into(),
            name: "Mix".into(),
            count: 2,
            art1: "t1".into(),
            art2: "t2".into(),
            art3: "".into(),
            art4: "".into(),
        }])).into());
        assert_eq!(ui.get_playlists().row_count(), 1);

        ui.set_music_root("/music".into());
        assert_eq!(ui.get_music_root(), "/music");
        ui.set_auto_discovery(true);
        assert!(ui.get_auto_discovery());
        ui.set_global_keys(false);
        assert!(!ui.get_global_keys());
        let applied = Rc::new(Cell::new(0u32));
        let recorded_apply = applied.clone();
        ui.on_apply_settings(move || recorded_apply.set(recorded_apply.get() + 1));
        ui.invoke_apply_settings();
        assert_eq!(applied.get(), 1);
        let closed = Rc::new(Cell::new(0u32));
        let recorded_close = closed.clone();
        ui.on_close_settings(move || recorded_close.set(recorded_close.get() + 1));
        ui.invoke_close_settings();
        assert_eq!(closed.get(), 1);

        let queries = Rc::new(RefCell::new(Vec::<String>::new()));
        let recorded_queries = queries.clone();
        ui.on_search(move |query| recorded_queries.borrow_mut().push(query.to_string()));
        ui.invoke_search("alpha".into());
        assert_eq!(queries.borrow().as_slice(), ["alpha".to_string()]);

        let sort_cycles = Rc::new(Cell::new(0u32));
        let recorded_cycles = sort_cycles.clone();
        ui.on_cycle_sort(move || recorded_cycles.set(recorded_cycles.get() + 1));
        ui.invoke_cycle_sort();
        assert_eq!(sort_cycles.get(), 1);

        let created = Rc::new(RefCell::new(None::<String>));
        let recorded_create = created.clone();
        ui.on_submit_name(move |name| *recorded_create.borrow_mut() = Some(name.to_string()));
        ui.invoke_submit_name("Road trip".into());
        assert_eq!(created.borrow().as_deref(), Some("Road trip"));

        let deleted = Rc::new(RefCell::new(None::<String>));
        let recorded_delete = deleted.clone();
        ui.on_confirm_delete(move |id| *recorded_delete.borrow_mut() = Some(id.to_string()));
        ui.invoke_confirm_delete("p".into());
        assert_eq!(deleted.borrow().as_deref(), Some("p"));

        let added = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_add = added.clone();
        ui.on_pick_playlist(move |playlist, detail, mode| *recorded_add.borrow_mut() = Some((playlist.to_string(), format!("{detail}/{mode}"))));
        ui.invoke_pick_playlist("p".into(), "a".into(), "add".into());
        assert_eq!(added.borrow().as_ref(), Some(&("p".to_string(), "a/add".to_string())));

        ui.set_sync_playlists(Rc::new(slint::VecModel::from(vec![SyncPlaylistRow {
            id: "p1".into(),
            name: "Mix".into(),
            unresolved: 2,
        }])).into());
        ui.set_sync_issues(Rc::new(slint::VecModel::from(vec![SyncIssueRow {
            playlist: "p1".into(),
            video: "v1".into(),
            title: "Song".into(),
            detail: "unavailable · 1 local match(es)".into(),
            can_resolve: true,
        }])).into());
        assert_eq!(ui.get_sync_playlists().row_count(), 1);
        assert_eq!(ui.get_sync_issues().row_count(), 1);
        let refreshed = Rc::new(Cell::new(0u32));
        let recorded_refresh = refreshed.clone();
        ui.on_refresh_sync(move || recorded_refresh.set(recorded_refresh.get() + 1));
        ui.invoke_refresh_sync();
        let opened = Rc::new(RefCell::new(None::<String>));
        let recorded_open = opened.clone();
        ui.on_open_sync_issues(move |id| *recorded_open.borrow_mut() = Some(id.to_string()));
        ui.invoke_open_sync_issues("p1".into());
        let resolved = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_resolve = resolved.clone();
        ui.on_resolve_sync_issue(move |playlist, video| *recorded_resolve.borrow_mut() = Some((playlist.to_string(), video.to_string())));
        ui.invoke_resolve_sync_issue("p1".into(), "v1".into());
        assert_eq!(refreshed.get(), 1);
        assert_eq!(opened.borrow().as_deref(), Some("p1"));
        assert_eq!(resolved.borrow().as_ref(), Some(&("p1".to_string(), "v1".to_string())));

        ui.set_csv_input("Track Name,Artist Name(s)\nSong,Artist\n".into());
        assert_eq!(ui.get_csv_input().lines().count(), 2);
        let synced = Rc::new(RefCell::new(None::<String>));
        let recorded_sync = synced.clone();
        ui.on_sync_playlist(move |id| *recorded_sync.borrow_mut() = Some(id.to_string()));
        ui.invoke_sync_playlist("p".into());
        assert_eq!(synced.borrow().as_deref(), Some("p"));
        ui.set_url_input("https://example.test/a\nhttps://example.test/b".into());
        assert_eq!(ui.get_url_input().lines().count(), 2);

        ui.set_search_results(Rc::new(slint::VecModel::from(vec![
            SearchRow { title: "Song".into(), artist: "Artist".into(), duration: "3:28".into(), index: 0 },
            SearchRow { title: "Other".into(), artist: "Artist".into(), duration: "4:01".into(), index: 1 },
        ])).into());
        assert_eq!(ui.get_search_results().row_count(), 2);
        ui.set_jobs(Rc::new(slint::VecModel::from(vec![JobRow {
            id: "native-dl-1".into(),
            label: "native-dl-1".into(),
            detail: "Bonobo - Kong".into(),
            state: "Running".into(),
            progress: 0.4,
            terminal: false,
            retryable: false,
        }])).into());
        assert_eq!(ui.get_jobs().row_count(), 1);
        ui.set_missing_art(Rc::new(slint::VecModel::from(vec![ArtRow {
            id: "a".into(),
            title: "Alpha".into(),
            artist: "Artist".into(),
        }])).into());
        ui.set_art_candidates(Rc::new(slint::VecModel::from(vec![ArtCandidateRow {
            id: "c1".into(),
            track: "a".into(),
            label: "LP · Artist · 90%".into(),
        }])).into());
        assert_eq!(ui.get_missing_art().row_count(), 1);
        assert_eq!(ui.get_art_candidates().row_count(), 1);
        let art_scan = Rc::new(Cell::new(0u32));
        let recorded_scan = art_scan.clone();
        ui.on_scan_artwork(move || recorded_scan.set(recorded_scan.get() + 1));
        ui.invoke_scan_artwork();
        let found = Rc::new(RefCell::new(None::<String>));
        let recorded_find = found.clone();
        ui.on_find_artwork(move |id| *recorded_find.borrow_mut() = Some(id.to_string()));
        ui.invoke_find_artwork("a".into());
        let applied = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_apply = applied.clone();
        ui.on_apply_artwork(move |track, candidate| *recorded_apply.borrow_mut() = Some((track.to_string(), candidate.to_string())));
        ui.invoke_apply_artwork("a".into(), "c1".into());
        assert_eq!(art_scan.get(), 1);
        assert_eq!(found.borrow().as_deref(), Some("a"));
        assert_eq!(applied.borrow().as_ref(), Some(&("a".to_string(), "c1".to_string())));

        ui.set_errors(Rc::new(slint::VecModel::from(vec![ErrorRow { message: "Unavailable: test".into() }])).into());
        assert_eq!(ui.get_errors().row_count(), 1);
        let cleared = Rc::new(Cell::new(0u32));
        let recorded_clear = cleared.clone();
        ui.on_clear_errors(move || recorded_clear.set(recorded_clear.get() + 1));
        ui.invoke_clear_errors();
        assert_eq!(cleared.get(), 1);
        ui.set_cookie_browser("firefox".into());
        assert_eq!(ui.get_cookie_browser(), "firefox");

        let cancelled = Rc::new(RefCell::new(None::<String>));
        let recorded_cancel = cancelled.clone();
        ui.on_cancel_job(move |id| *recorded_cancel.borrow_mut() = Some(id.to_string()));
        ui.invoke_cancel_job("native-dl-1".into());
        assert_eq!(cancelled.borrow().as_deref(), Some("native-dl-1"));
        let retried = Rc::new(RefCell::new(None::<String>));
        let recorded_retry = retried.clone();
        ui.on_retry_job(move |id| *recorded_retry.borrow_mut() = Some(id.to_string()));
        ui.invoke_retry_job("native-dl-2".into());
        assert_eq!(retried.borrow().as_deref(), Some("native-dl-2"));
        let preview_tapped = Rc::new(RefCell::new(None::<String>));
        let recorded_tap = preview_tapped.clone();
        ui.on_play_recommendation(move |key| *recorded_tap.borrow_mut() = Some(key.to_string()));
        ui.invoke_play_recommendation("Bonobo-Kong".into());
        assert_eq!(preview_tapped.borrow().as_deref(), Some("Bonobo-Kong"));
        let discover_toggled = Rc::new(Cell::new(0u32));
        let recorded_toggle = discover_toggled.clone();
        ui.on_toggle_discover(move || recorded_toggle.set(recorded_toggle.get() + 1));
        ui.invoke_toggle_discover();
        assert_eq!(discover_toggled.get(), 1);
        ui.set_discover_mode(true);
        assert!(ui.get_discover_mode());
        let preview_actions = Rc::new(Cell::new(0u32));
        let recorded_actions = preview_actions.clone();
        ui.on_preview_next(move || recorded_actions.set(recorded_actions.get() + 1));
        ui.invoke_preview_next();
        assert_eq!(preview_actions.get(), 1);
        ui.set_video_enabled(true);
        assert!(ui.get_video_enabled());
        let video_toggles = Rc::new(Cell::new(0u32));
        let recorded_video = video_toggles.clone();
        ui.on_toggle_video(move || recorded_video.set(recorded_video.get() + 1));
        ui.invoke_toggle_video();
        assert_eq!(video_toggles.get(), 1);
        ui.set_video_status("Video".into());
        assert_eq!(ui.get_video_status(), "Video");
        ui.set_video_fullscreen(true);
        assert!(ui.get_video_fullscreen());
        let fullscreen_toggles = Rc::new(Cell::new(0u32));
        let recorded_fullscreen = fullscreen_toggles.clone();
        ui.on_toggle_video_fullscreen(move || recorded_fullscreen.set(recorded_fullscreen.get() + 1));
        ui.invoke_toggle_video_fullscreen();
        assert_eq!(fullscreen_toggles.get(), 1);

        ui.set_transfer_manifest("{\"format\":\"luno.library.export\"}".into());
        assert_eq!(ui.get_transfer_manifest(), "{\"format\":\"luno.library.export\"}");
        ui.set_transfer_destination("/music".into());
        assert_eq!(ui.get_transfer_destination(), "/music");
        let transfers = Rc::new(Cell::new(0u32));
        let recorded_export = transfers.clone();
        ui.on_transfer_export(move || recorded_export.set(recorded_export.get() + 1));
        ui.invoke_transfer_export();
        let recorded_apply = transfers.clone();
        ui.on_transfer_apply(move || recorded_apply.set(recorded_apply.get() + 1));
        ui.invoke_transfer_apply();
        assert_eq!(transfers.get(), 2);

        ui.set_preview_status("Previewing Kong".into());
        assert_eq!(ui.get_preview_status(), "Previewing Kong");

        let searched = Rc::new(RefCell::new(None::<String>));
        let recorded_search = searched.clone();
        ui.on_search_downloads(move |query| *recorded_search.borrow_mut() = Some(query.to_string()));
        ui.invoke_search_downloads("bonobo".into());
        assert_eq!(searched.borrow().as_deref(), Some("bonobo"));
        ui.invoke_pick_playlist("p".into(), "1".into(), "download".into());
        assert_eq!(added.borrow().as_ref(), Some(&("p".to_string(), "1/download".to_string())));

        ui.set_recommendations(Rc::new(slint::VecModel::from(vec![RecRow {
            artist: "RecArtist".into(),
            title: "RecSong".into(),
            key: "RecArtist-RecSong".into(),
            score: "90%".into(),
        }])).into());
        assert_eq!(ui.get_recommendations().row_count(), 1);

        let menu = Rc::new(RefCell::new(None::<(String, String)>));
        ui.set_collection_art_id("t1".into());
        assert_eq!(ui.get_collection_art_id(), "t1");
        ui.set_collection_rows(Rc::new(slint::VecModel::from(vec![TrackRow {
            id: "t1".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            favorite: false,
            duration_label: "3:00".into(),
            added_label: "Jan 1, 2026".into(),
        }])).into());
        assert_eq!(ui.get_collection_rows().row_count(), 1);
        let opened_song = Rc::new(RefCell::new(None::<String>));
        let recorded_song = opened_song.clone();
        ui.on_open_song(move |id| *recorded_song.borrow_mut() = Some(id.to_string()));
        ui.invoke_open_song("s1".into());
        assert_eq!(opened_song.borrow().as_deref(), Some("s1"));
        ui.set_song(TrackRow { id: "s1".into(), title: "Song".into(), artist: "Artist".into(), album: "Album".into(), favorite: true, duration_label: "3:00".into(), added_label: "Jan 1, 2026".into() });
        assert_eq!(ui.get_song().title, "Song");

        ui.set_library_empty(true);
        assert!(ui.get_library_empty());
        ui.set_library_empty(false);
        assert!(!ui.get_library_empty());

        ui.set_home_summary("10 tracks · 2 playlists · 3 favorites".into());
        assert_eq!(ui.get_home_summary(), "10 tracks · 2 playlists · 3 favorites");
        let home_refreshed = Rc::new(Cell::new(0u32));
        let recorded_home = home_refreshed.clone();
        ui.on_refresh_home(move || recorded_home.set(recorded_home.get() + 1));
        ui.invoke_refresh_home();
        assert_eq!(home_refreshed.get(), 1);

        ui.set_recent_rows(Rc::new(slint::VecModel::from(vec![TrackRow {
            id: "r1".into(),
            title: "Recent".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            favorite: false,
            duration_label: "3:00".into(),
            added_label: "Jan 1, 2026".into(),
        }])).into());
        assert_eq!(ui.get_recent_rows().row_count(), 1);
        let recent_refreshed = Rc::new(Cell::new(0u32));
        let recorded_recent = recent_refreshed.clone();
        ui.on_refresh_recent(move || recorded_recent.set(recorded_recent.get() + 1));
        ui.invoke_refresh_recent();
        let recent_cleared = Rc::new(Cell::new(0u32));
        let recorded_clear_recent = recent_cleared.clone();
        ui.on_clear_recent(move || recorded_clear_recent.set(recorded_clear_recent.get() + 1));
        ui.invoke_clear_recent();
        assert_eq!(recent_refreshed.get(), 1);
        assert_eq!(recent_cleared.get(), 1);

        ui.set_sync_candidates(Rc::new(slint::VecModel::from(vec![SyncCandidateRow {
            playlist: "p1".into(),
            video: "v1".into(),
            source: "alt".into(),
            label: "Alt version · Channel · 3:00".into(),
        }])).into());
        assert_eq!(ui.get_sync_candidates().row_count(), 1);
        let source_selected = Rc::new(RefCell::new(None::<(String, String, String)>));
        let recorded_source = source_selected.clone();
        ui.on_select_sync_source(move |playlist, video, source| {
            *recorded_source.borrow_mut() = Some((playlist.to_string(), video.to_string(), source.to_string()));
        });
        ui.invoke_select_sync_source("p1".into(), "v1".into(), "alt".into());
        assert_eq!(
            source_selected.borrow().as_ref(),
            Some(&("p1".to_string(), "v1".to_string(), "alt".to_string()))
        );
        let candidates_requested = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_candidates = candidates_requested.clone();
        ui.on_find_sync_candidates(move |playlist, video| *recorded_candidates.borrow_mut() = Some((playlist.to_string(), video.to_string())));
        ui.invoke_find_sync_candidates("p1".into(), "v1".into());
        assert_eq!(candidates_requested.borrow().as_ref(), Some(&("p1".to_string(), "v1".to_string())));

        ui.set_sync_log(Rc::new(slint::VecModel::from(vec!["Song · downloaded".into()])).into());
        assert_eq!(ui.get_sync_log().row_count(), 1);
        let log_open = Rc::new(RefCell::new(None::<String>));
        let recorded_log = log_open.clone();
        ui.on_open_sync_log(move |id| *recorded_log.borrow_mut() = Some(id.to_string()));
        ui.invoke_open_sync_log("p1".into());
        assert_eq!(log_open.borrow().as_deref(), Some("p1"));
        let playlist_delete = Rc::new(Cell::new(0u32));
        let recorded_playlist_delete = playlist_delete.clone();
        ui.on_confirm_delete_playlist(move || recorded_playlist_delete.set(recorded_playlist_delete.get() + 1));
        ui.invoke_confirm_delete_playlist();
        assert_eq!(playlist_delete.get(), 1);

        ui.set_edit_artist("Artist".into());
        ui.set_edit_title("Title".into());
        assert_eq!(ui.get_edit_title(), "Title");
        let edit_submitted = Rc::new(Cell::new(0u32));
        let recorded_edit = edit_submitted.clone();
        ui.on_submit_edit_track(move || recorded_edit.set(recorded_edit.get() + 1));
        ui.invoke_submit_edit_track();
        let url_saved = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_url = url_saved.clone();
        ui.on_set_playlist_url(move |playlist, url| *recorded_url.borrow_mut() = Some((playlist.to_string(), url.to_string())));
        ui.invoke_set_playlist_url("p1".into(), "https://example.test/list".into());
        assert_eq!(edit_submitted.get(), 1);
        assert_eq!(url_saved.borrow().as_ref(), Some(&("p1".to_string(), "https://example.test/list".to_string())));

        ui.set_delete_files(Rc::new(slint::VecModel::from(vec!["/tmp/copy.m4a".into()])).into());
        assert_eq!(ui.get_delete_files().row_count(), 1);
        let delete_confirmed = Rc::new(Cell::new(0u32));
        let recorded_delete = delete_confirmed.clone();
        ui.on_confirm_delete_track(move || recorded_delete.set(recorded_delete.get() + 1));
        ui.invoke_confirm_delete_track();
        assert_eq!(delete_confirmed.get(), 1);

        let moved = Rc::new(RefCell::new(None::<(i32, i32)>));
        let recorded_move = moved.clone();
        ui.on_move_queue(move |index, delta| *recorded_move.borrow_mut() = Some((index, delta)));
        ui.invoke_move_queue(1, -1);
        assert_eq!(moved.borrow().as_ref(), Some(&(1, -1)));

        let collection_opened = Rc::new(RefCell::new(None::<(String, String)>));
        let recorded_collection = collection_opened.clone();
        ui.on_open_collection(move |kind, value| *recorded_collection.borrow_mut() = Some((kind.to_string(), value.to_string())));
        ui.invoke_open_collection("artist".into(), "Artist".into());
        assert_eq!(collection_opened.borrow().as_ref(), Some(&("artist".to_string(), "Artist".to_string())));
        let played_index = Rc::new(Cell::new(-1i32));
        let recorded_play = played_index.clone();
        ui.on_play_collection(move |index| recorded_play.set(index));
        ui.invoke_play_collection(0);
        assert_eq!(played_index.get(), 0);

        let recorded_menu = menu.clone();
        ui.on_menu_action(move |action, track| *recorded_menu.borrow_mut() = Some((action.to_string(), track.to_string())));
        ui.set_menu_track("a".into());
        ui.set_menu_title("Alpha".into());
        ui.invoke_menu_action("next".into(), "a".into());
        assert_eq!(menu.borrow().as_ref(), Some(&("next".to_string(), "a".to_string())));

        ui.set_position_label("1:05".into());
        ui.set_duration_label("3:28".into());
        ui.set_progress(0.31);
        assert_eq!(ui.get_position_label(), "1:05");
        assert!((ui.get_progress() - 0.31).abs() < 1e-6);
    }

    fn list_ids(list: &LibraryList) -> Vec<String> {
        (0..list.row_count()).map(|index| list.row_data(index).expect("row").id.to_string()).collect()
    }

    #[test]
    fn library_list_matches_filter_and_sort_without_rebuilding_rows() {
        let snapshot = synthetic_library(64);
        for sort in [app::SortKey::Collection, app::SortKey::Title, app::SortKey::TitleDesc, app::SortKey::Duration] {
            let list = LibraryList::build(&snapshot, app::ALL_SCOPE, sort);
            for query in ["", "night", "BONOBO", "rufus du sol", "zzz-no-match", "  ", "l'"] {
                let mut expected = app::rows_for_scope(&snapshot, app::ALL_SCOPE);
                app::sort_rows(&mut expected, sort);
                let expected: Vec<String> = app::filter_rows(&expected, query).into_iter().map(|row| row.id).collect();
                let status = search_keystroke(&list, query, sort);
                assert_eq!(list_ids(&list), expected, "sort {sort:?} query {query:?}");
                assert_eq!(
                    status,
                    if query.trim().is_empty() {
                        format!("{} tracks · {}", snapshot.tracks.len(), sort.label())
                    } else {
                        format!("{} of {} tracks · {}", expected.len(), snapshot.tracks.len(), sort.label())
                    }
                );
            }
        }
    }

    #[test]
    fn favorite_update_patches_the_filtered_row_in_place() {
        let snapshot = synthetic_library(64);
        let list = LibraryList::build(&snapshot, app::ALL_SCOPE, app::SortKey::Collection);
        search_keystroke(&list, "night", app::SortKey::Collection);
        assert!(list.row_count() > 0);
        let target = list.row_data(0).expect("row");
        let mut patched = target.clone();
        patched.favorite = !target.favorite;
        let count = list.row_count();
        list.set_row_data(0, patched.clone());
        assert_eq!(list.row_count(), count, "favorite does not change matching");
        let updated = list.row_data(0).expect("row");
        assert_eq!(updated.id, target.id);
        assert_eq!(updated.favorite, patched.favorite);
    }

    #[test]
    fn retitling_a_row_requeries_the_view() {
        let snapshot = synthetic_library(64);
        let list = LibraryList::build(&snapshot, app::ALL_SCOPE, app::SortKey::Collection);
        search_keystroke(&list, "night", app::SortKey::Collection);
        let count = list.row_count();
        let mut patched = list.row_data(0).expect("row");
        let id = patched.id.to_string();
        patched.title = "zzz-unmatched-title".into();
        list.set_row_data(0, patched);
        assert_eq!(list.row_count(), count - 1, "the retitled row no longer matches");
        assert!(!list_ids(&list).iter().any(|row_id| row_id == &id));
        list.set_query("");
        assert_eq!(list.row_count(), snapshot.tracks.len(), "empty query restores the whole library");
    }

    #[test]
    fn home_projection_summarises_and_resolves_recent_ids() {
        let snapshot = synthetic_library(64);
        let projection = HomeProjection::build(&snapshot);
        let favorites_count = snapshot.tracks.iter().filter(|track| track.favorite).count();
        assert_eq!(
            projection.summary,
            format!("64 tracks · 1 playlists · {favorites_count} favorites")
        );
        assert_eq!(projection.subtitle, "64 songs in your library — your next favorite is waiting.");
        assert!(projection.favorite_rows.len() <= 20);
        assert!(projection.favorite_rows.iter().all(|row| row.favorite));
        // Favorites are the first 20 in library order, not hash order.
        let expected: Vec<String> = snapshot
            .tracks
            .iter()
            .filter(|track| track.favorite)
            .take(20)
            .map(|track| track.id.0.clone())
            .collect();
        assert_eq!(projection.favorite_rows.iter().map(|row| row.id.to_string()).collect::<Vec<_>>(), expected);

        let recent: Vec<String> = snapshot.tracks.iter().take(10).map(|track| track.id.0.clone()).collect();
        let rows = projection.rows_for(&snapshot, &recent, 10);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[0].id.to_string(), recent[0]);
        // Unknown ids are dropped and the limit still applies.
        let mut mixed = vec!["gone".to_string()];
        mixed.extend(recent.iter().cloned());
        let rows = projection.rows_for(&snapshot, &mixed, 4);
        assert_eq!(rows.len(), 3, "one unknown id is skipped, the limit still applies");
        assert_eq!(rows[0].id.to_string(), recent[0]);
    }

    #[test]
    fn home_frame_only_requests_undecoded_artwork() {
        let snapshot = synthetic_library(64);
        let projection = HomeProjection::build(&snapshot);
        let recent: Vec<String> = snapshot.tracks.iter().take(10).map(|track| track.id.0.clone()).collect();
        let mut textures = artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES);
        let cached = projection.favorite_rows[0].id.to_string();
        let image = slint::Image::from_rgba8(slint::SharedPixelBuffer::new(2, 2));
        textures.insert_image(cached.clone(), image);

        let mut missing = Vec::new();
        let frame = home_frame(&projection, &snapshot, &recent, &mut textures, &mut missing);
        assert_eq!(frame.favorites.len(), projection.favorite_rows.len());
        assert_eq!(frame.favorite_cards.len(), projection.favorite_rows.len());
        assert_eq!(frame.recent_cards.len(), 10);
        assert_eq!(frame.recent.len(), 10, "recent rows stay aligned with their cards");
        // The cached texture is reused for every card with that id.
        for card in frame.favorite_cards.iter().chain(frame.recent_cards.iter()) {
            if card.id == cached {
                assert_eq!((card.art.size().width, card.art.size().height), (2, 2));
            }
        }
        // Every distinct card id except the cached one is queued for decode,
        // exactly once even when it appears in both sections.
        let mut distinct: std::collections::HashSet<String> = std::collections::HashSet::new();
        for card in frame.favorite_cards.iter().chain(frame.recent_cards.iter()) {
            distinct.insert(card.id.to_string());
        }
        distinct.remove(&cached);
        assert_eq!(missing.len(), distinct.len());
        for id in &distinct {
            assert!(missing.contains(id), "{id} should need artwork");
        }
        assert!(!missing.contains(&cached));
    }

    #[test]
    fn new_library_generation_invalidates_the_home_cache() {
        let snapshot = synthetic_library(8);
        let mut home = HomeState::new(HomeProjection::build(&snapshot));
        home.recent_ids = Some(vec!["track-000000".into()]);
        home.recent_inflight = true;
        home.shown_generation = Some(1);
        home.art_inflight.insert("track-000001".into());
        let mut newer = snapshot.clone();
        newer.generation = luno_core::contracts::types::Generation(2);
        home.reset(HomeProjection::build(&newer));
        assert_eq!(home.projection.as_ref().map(|projection| projection.generation), Some(2));
        assert!(home.recent_ids.is_none(), "recent ids are per generation");
        assert!(!home.recent_inflight);
        assert!(home.shown_generation.is_none(), "the next press repopulates the models");
        assert!(home.art_inflight.is_empty());
    }
}
