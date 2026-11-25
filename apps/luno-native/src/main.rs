//! Native Luno shell — one process, no webview.
//!
//! Library surfaces (migration P3.1/P3.2): sidebar scopes (All Music,
//! Favorites, playlists), 56 px track rows with 256 px artwork, transport,
//! and a typed-event pump for now-playing state.

mod app;
mod artwork;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use luno_core::contracts::events::{Command, Event};
use luno_core::contracts::types::{LibrarySnapshot, PlaybackStatus, TrackId};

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

/// Rebuild the visible list for a scope and return its playback context.
fn apply_scope(ui: &MainWindow, snapshot: &LibrarySnapshot, scope: &str) -> Vec<TrackId> {
    let rows = app::rows_for_scope(snapshot, scope);
    let ids: Vec<TrackId> = rows.iter().map(|row| TrackId(row.id.clone())).collect();
    let ui_rows: Vec<TrackRow> = rows
        .iter()
        .map(|row| TrackRow {
            id: row.id.clone().into(),
            title: row.title.clone().into(),
            artist: row.artist.clone().into(),
            album: row.album.clone().into(),
        })
        .collect();
    let scope_name = app::scopes(snapshot)
        .into_iter()
        .find(|entry| entry.id == scope)
        .map(|entry| entry.name)
        .unwrap_or_else(|| scope.to_string());
    ui.set_tracks(Rc::new(slint::VecModel::from(ui_rows)).into());
    ui.set_scope_id(scope.into());
    ui.set_scope_name(scope_name.as_str().into());
    ui.set_status(format!("{} tracks · native shell", rows.len()).into());
    ids
}

fn main() -> Result<(), slint::PlatformError> {
    let requested_root = music_root_from_args();
    let state = match app::bootstrap(requested_root.clone()) {
        Ok(state) => state,
        Err(message) => {
            eprintln!("[luno-native] {message}");
            std::process::exit(1);
        }
    };

    // Headless smoke: engine link + scan + artwork extraction, no window.
    if std::env::args().any(|arg| arg == "--self-check") {
        let snapshot = state.library();
        let rows = app::track_rows(&snapshot);
        let roots = state.scan_roots();
        let root_label = roots.first().map(|root| root.display().to_string()).unwrap_or_default();
        println!("self-check ok: {} tracks from {}", rows.len(), root_label);
        if let Some(first) = rows.first() {
            println!("first row: {} — {}", first.title, first.artist);
        }
        let scopes = app::scopes(&snapshot);
        println!("scopes: {} ({} playlists)", scopes.len(), scopes.len().saturating_sub(2));
        if let Some(favorites) = scopes.iter().find(|entry| entry.id == app::FAVORITES_SCOPE) {
            println!("favorites: {} tracks", favorites.count);
        }
        if let Some(playlist) = scopes.iter().find(|entry| entry.id != app::ALL_SCOPE && entry.id != app::FAVORITES_SCOPE) {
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
        return Ok(());
    }

    let snapshot = state.library();
    let titles: HashMap<String, String> = snapshot
        .tracks
        .iter()
        .map(|track| (track.id.0.clone(), track.title.clone()))
        .collect();
    let scope_rows: Vec<ScopeRow> = app::scopes(&snapshot)
        .into_iter()
        .map(|entry| ScopeRow {
            id: entry.id.into(),
            name: entry.name.into(),
            count: entry.count as i32,
        })
        .collect();

    let ui = MainWindow::new()?;
    ui.set_scopes(Rc::new(slint::VecModel::from(scope_rows)).into());
    let context = Rc::new(RefCell::new(Vec::new()));
    *context.borrow_mut() = apply_scope(&ui, &snapshot, app::ALL_SCOPE);

    // Sidebar: switch scope, rebuild rows + playback context.
    {
        let ui_weak = ui.as_weak();
        let snapshot = snapshot.clone();
        let context = context.clone();
        ui.on_select_scope(move |scope| {
            let Some(ui) = ui_weak.upgrade() else { return };
            *context.borrow_mut() = apply_scope(&ui, &snapshot, scope.as_str());
        });
    }
    // Row click: play within the active scope's order.
    {
        let state = state.clone();
        let weak = ui.as_weak();
        let titles = titles.clone();
        let context = context.clone();
        ui.on_play_track(move |id| {
            let ids = context.borrow();
            let Some(index) = ids.iter().position(|track| track.0 == id.as_str()) else { return };
            if let Some(ui) = weak.upgrade() {
                if let Some(title) = titles.get(id.as_str()) {
                    ui.set_now_playing(title.as_str().into());
                }
                ui.set_playing(true);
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
    // Row artwork: raw 256 px bytes from the core, decoded once into a
    // budgeted texture cache (no base64, no webview decoder).
    {
        let state = state.clone();
        let textures = Rc::new(RefCell::new(artwork::ArtworkTextures::new(artwork::TEXTURE_BUDGET_BYTES)));
        ui.on_artwork_for(move |id| textures.borrow_mut().for_track(&state, id.as_str()));
    }
    // Typed-event pump: no JSON, no webview bridge.
    {
        let state = state.clone();
        let titles = titles.clone();
        let weak = ui.as_weak();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
            let Some(ui) = weak.upgrade() else { return };
            for envelope in state.pending_events() {
                if let Event::PlaybackSnapshot { snapshot } = &envelope.event {
                    if let Some(id) = &snapshot.audible_track_id {
                        if let Some(title) = titles.get(&id.0) {
                            ui.set_now_playing(title.as_str().into());
                        }
                    }
                    ui.set_playing(matches!(snapshot.status, PlaybackStatus::Playing));
                }
                state.acknowledge_event(&envelope.event_id);
            }
        });
        // Keep the timer alive for the whole event loop.
        std::mem::forget(timer);
    }

    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;
    use std::cell::RefCell;

    fn row(id: &str, title: &str) -> TrackRow {
        TrackRow { id: id.into(), title: title.into(), artist: "A".into(), album: "LP".into() }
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
    }
}
