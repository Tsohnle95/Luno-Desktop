//! Native Luno shell — one process, no webview.
//!
//! First vertical slice (migration P3.1–P3.3): real library list from the
//! engine, transport commands, and a typed-event pump for now-playing state.
//! Artwork surfaces follow in P3.4.

mod app;
mod artwork;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use luno_core::contracts::events::{Command, Event};
use luno_core::contracts::types::{PlaybackStatus, TrackId};

slint::include_modules!();

fn music_root_from_args() -> Result<PathBuf, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(position) = args.iter().position(|arg| arg == "--music-root") {
        return args
            .get(position + 1)
            .map(PathBuf::from)
            .ok_or_else(|| "--music-root needs a path".to_string());
    }
    if let Some(root) = std::env::var_os("LUNO_MUSIC_ROOT") {
        return Ok(PathBuf::from(root));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_string())?;
    let candidate = PathBuf::from(home).join("Music/app_music_folder");
    if candidate.is_dir() {
        Ok(candidate)
    } else {
        Err("no music root: pass --music-root <path> or set LUNO_MUSIC_ROOT".into())
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let music_root = match music_root_from_args() {
        Ok(root) => root,
        Err(message) => {
            eprintln!("[luno-native] {message}");
            std::process::exit(2);
        }
    };
    let state = match app::bootstrap(music_root.clone()) {
        Ok(state) => state,
        Err(message) => {
            eprintln!("[luno-native] {message}");
            std::process::exit(1);
        }
    };

    // Headless smoke: exercises the engine link + scan without opening a
    // window (usable on CI and from a terminal).
    if std::env::args().any(|arg| arg == "--self-check") {
        let rows = app::track_rows(&state.library());
        println!("self-check ok: {} tracks from {}", rows.len(), music_root.display());
        if let Some(first) = rows.first() {
            println!("first row: {} — {}", first.title, first.artist);
        }
        // Prove the raw-artwork path end to end (core extraction → decode)
        // without a window.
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
    let rows = app::track_rows(&snapshot);
    let titles: HashMap<String, String> = rows.iter().map(|row| (row.id.clone(), row.title.clone())).collect();
    let track_ids: Vec<TrackId> = rows.iter().map(|row| TrackId(row.id.clone())).collect();
    let ui_rows: Vec<TrackRow> = rows
        .iter()
        .map(|row| TrackRow {
            id: row.id.clone().into(),
            title: row.title.clone().into(),
            artist: row.artist.clone().into(),
            album: row.album.clone().into(),
        })
        .collect();
    let row_ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    let row_titles: Vec<String> = rows.iter().map(|row| row.title.clone()).collect();

    let ui = MainWindow::new()?;
    ui.set_tracks(Rc::new(slint::VecModel::from(ui_rows)).into());
    ui.set_status(format!("{} tracks · native shell", rows.len()).into());

    // Row click: play the track in full-library order.
    {
        let state = state.clone();
        let ids = track_ids.clone();
        let order: Vec<String> = row_ids.clone();
        let titles = row_titles.clone();
        let weak = ui.as_weak();
        ui.on_play_track(move |id| {
            let Some(index) = order.iter().position(|candidate| candidate == id.as_str()) else { return };
            if let Some(ui) = weak.upgrade() {
                ui.set_now_playing(titles[index].as_str().into());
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

    #[test]
    fn library_model_and_transport_callbacks_wire_without_a_display() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().expect("window instantiates");
        let rows = vec![
            TrackRow { id: "a".into(), title: "Alpha".into(), artist: "A".into(), album: "LP".into() },
            TrackRow { id: "b".into(), title: "Beta".into(), artist: "B".into(), album: "".into() },
        ];
        ui.set_tracks(Rc::new(slint::VecModel::from(rows)).into());
        assert_eq!(ui.get_tracks().row_count(), 2);

        ui.on_artwork_for(|_| slint::Image::default());
        let empty = ui.invoke_artwork_for("missing".into());
        assert_eq!((empty.size().width, empty.size().height), (0, 0));

        let played = Rc::new(RefCell::new(None::<String>));
        let recorded = played.clone();
        ui.on_play_track(move |id| *recorded.borrow_mut() = Some(id.to_string()));
        ui.invoke_play_track("b".into());
        assert_eq!(played.borrow().as_deref(), Some("b"));
    }
}
