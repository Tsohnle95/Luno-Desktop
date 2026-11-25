//! Native-shell application logic kept out of the Slint wiring so it can be
//! unit-tested without a UI (and reused by the Tauri shell later).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use luno_core::contracts::events::{Command, CommandEnvelope};
use luno_core::contracts::types::{CONTRACT_VERSION, LibrarySnapshot, TrackId};
use luno_core::state::AppState;

/// Row data is deliberately UI-framework-free; the Slint layer converts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowData {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
}

pub fn track_rows(snapshot: &LibrarySnapshot) -> Vec<RowData> {
    snapshot
        .tracks
        .iter()
        .map(|track| RowData {
            id: track.id.0.clone(),
            title: track.title.clone(),
            artist: track.artist.clone().unwrap_or_default(),
            album: track.album.clone().unwrap_or_default(),
        })
        .collect()
}

/// Scan the given music root and wait for the first published generation.
pub fn bootstrap(music_root: PathBuf) -> Result<Arc<AppState>, String> {
    if !music_root.is_dir() {
        return Err(format!("music root is not a directory: {}", music_root.display()));
    }
    let state = AppState::new(8);
    state.set_scan_roots(vec![music_root]);
    state.scan_async().map_err(|error| format!("library scan could not start: {error:?}"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if state.library().generation.0 > 0 {
            return Ok(Arc::new(state));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("library scan did not finish within 30s".into())
}

fn dispatch(state: &AppState, request: &str, command: Command) {
    let envelope = CommandEnvelope {
        version: CONTRACT_VERSION,
        request_id: request.to_string(),
        command,
    };
    if let Err(error) = state.dispatch(envelope) {
        eprintln!("[luno-native] {request} failed: {error:?}");
    }
}

pub fn play_with_context(state: &AppState, track: &TrackId, context: &[TrackId]) {
    dispatch(
        state,
        "native-play",
        Command::PlayWithContext { track_id: track.clone(), context: context.to_vec() },
    );
}

pub fn transport(state: &AppState, command: Command) {
    dispatch(state, "native-transport", command);
}

#[cfg(test)]
mod tests {
    use super::*;
    use luno_core::contracts::types::{Generation, Playlist, Track};

    fn track(id: &str, title: &str, artist: Option<&str>, album: Option<&str>) -> Track {
        Track {
            id: TrackId(id.into()),
            path: None,
            title: title.into(),
            artist: artist.map(str::to_string),
            album: album.map(str::to_string),
            duration_ms: None,
            artwork_url: None,
            favorite: false,
            provider: None,
            added_ms: None,
        }
    }

    #[test]
    fn rows_preserve_library_order_and_fill_missing_metadata() {
        let snapshot = LibrarySnapshot {
            version: CONTRACT_VERSION,
            generation: Generation(1),
            tracks: vec![
                track("a", "Zed", Some("Artist"), Some("Album")),
                track("b", "Alpha", None, None),
            ],
            playlists: vec![Playlist { id: luno_core::contracts::types::PlaylistId("p".into()), name: "P".into(), path: None, url: None, ordered_track_ids: vec![] }],
        };
        let rows = track_rows(&snapshot);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "a");
        assert_eq!(rows[0].title, "Zed");
        assert_eq!(rows[0].artist, "Artist");
        assert_eq!(rows[0].album, "Album");
        assert_eq!(rows[1].artist, "");
        assert_eq!(rows[1].album, "");
    }

    #[test]
    fn missing_music_root_is_reported_not_panicked() {
        let result = bootstrap(PathBuf::from("/definitely/not/a/library"));
        let error = result.err().expect("non-directory root must fail");
        assert!(error.contains("not a directory"), "{error}");
    }
}
