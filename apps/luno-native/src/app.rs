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
    pub favorite: bool,
    pub added_ms: Option<u64>,
    pub duration_ms: Option<u64>,
}

/// Library sort modes, mirroring the web shell's table-head cycle plus the
/// collection order used by playlists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Collection,
    Title,
    TitleDesc,
    RecentlyAdded,
    OldestAdded,
    Duration,
    LongestDuration,
}

impl SortKey {
    pub fn next(self) -> Self {
        match self {
            Self::Collection => Self::Title,
            Self::Title => Self::TitleDesc,
            Self::TitleDesc => Self::RecentlyAdded,
            Self::RecentlyAdded => Self::OldestAdded,
            Self::OldestAdded => Self::Duration,
            Self::Duration => Self::LongestDuration,
            Self::LongestDuration => Self::Collection,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Collection => "Collection order",
            Self::Title => "Title A-Z",
            Self::TitleDesc => "Title Z-A",
            Self::RecentlyAdded => "Recently added",
            Self::OldestAdded => "Oldest added",
            Self::Duration => "Duration",
            Self::LongestDuration => "Longest duration",
        }
    }
}

/// Fold text for search the same way the web shell does: case, accents,
/// typographic quotes and dashes must not block a match.
pub fn normalize_filter_text(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    value
        .nfkd()
        .filter(|character| !matches!(character, '\u{0300}'..='\u{036f}'))
        .collect::<String>()
        .to_lowercase()
        .replace(['\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}'], "'")
        .replace(['\u{2013}', '\u{2014}'], "-")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Folded search text per row, aligned with the row order. A keystroke only
/// needs `key.contains(needle)`, so typing never rebuilds or reallocates the
/// row set.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // render_ui.rs includes this module without the list model
pub struct SearchKeys {
    keys: Vec<String>,
}

#[allow(dead_code)]
impl SearchKeys {
    /// Fold every row the same way [`filter_rows`] folds a row: title, artist
    /// and album joined with single spaces.
    pub fn from_rows(rows: &[RowData]) -> Self {
        Self {
            keys: rows
                .iter()
                .map(|row| normalize_filter_text(&format!("{} {} {}", row.title, row.artist, row.album)))
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn key(&self, index: usize) -> Option<&str> {
        self.keys.get(index).map(String::as_str)
    }

    pub fn set_key(&mut self, index: usize, key: String) {
        if let Some(slot) = self.keys.get_mut(index) {
            *slot = key;
        }
    }

    /// Replace `out` with the indices whose folded key contains `needle`.
    /// `needle` must already be folded (see [`normalize_filter_text`]).
    pub fn matching_indices(&self, needle: &str, out: &mut Vec<u32>) {
        out.clear();
        if needle.is_empty() {
            out.extend(0..self.keys.len() as u32);
            return;
        }
        out.extend(
            self.keys
                .iter()
                .enumerate()
                .filter(|(_, key)| key.contains(needle))
                .map(|(index, _)| index as u32),
        );
    }
}

/// Case/accent-insensitive substring filter over title, artist and album.
pub fn filter_rows(rows: &[RowData], query: &str) -> Vec<RowData> {
    let needle = normalize_filter_text(query);
    if needle.is_empty() {
        return rows.to_vec();
    }
    rows.iter()
        .filter(|row| normalize_filter_text(&format!("{} {} {}", row.title, row.artist, row.album)).contains(&needle))
        .cloned()
        .collect()
}

/// Apply a sort in place. Missing durations and dates sort last.
pub fn sort_rows(rows: &mut [RowData], key: SortKey) {
    let title = |row: &RowData| row.title.to_lowercase();
    let artist = |row: &RowData| row.artist.to_lowercase();
    let alphabetical = |left: &RowData, right: &RowData| title(left).cmp(&title(right)).then_with(|| artist(left).cmp(&artist(right)));
    match key {
        SortKey::Collection => {}
        SortKey::Title => rows.sort_by(alphabetical),
        SortKey::TitleDesc => rows.sort_by(|left, right| alphabetical(right, left)),
        SortKey::RecentlyAdded => rows.sort_by(|left, right| match (left.added_ms, right.added_ms) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }),
        SortKey::OldestAdded => rows.sort_by(|left, right| match (left.added_ms, right.added_ms) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }),
        SortKey::Duration => rows.sort_by(|left, right| match (left.duration_ms, right.duration_ms) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }),
        SortKey::LongestDuration => rows.sort_by(|left, right| match (left.duration_ms, right.duration_ms) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }),
    }
}

fn row_for(track: &luno_core::contracts::types::Track) -> RowData {
    RowData {
        id: track.id.0.clone(),
        title: track.title.clone(),
        artist: track.artist.clone().unwrap_or_default(),
        album: track.album.clone().unwrap_or_default(),
        favorite: track.favorite,
        added_ms: track.added_ms,
        duration_ms: track.duration_ms,
    }
}

pub fn track_rows(snapshot: &LibrarySnapshot) -> Vec<RowData> {
    snapshot.tracks.iter().map(row_for).collect()
}

/// Sidebar entry: virtual scopes plus physical playlists (Unsorted excluded,
/// matching the web shell's sidebar policy).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeEntry {
    pub id: String,
    pub name: String,
    pub count: usize,
}

pub const ALL_SCOPE: &str = "all";
pub const FAVORITES_SCOPE: &str = "favorites";
pub const UNSORTED_SCOPE: &str = "unsorted";
pub const ALBUM_PREFIX: &str = "album:";
/// Virtual scope: the 50 most-recently-added tracks, matching the web shell's
/// "Recently downloaded" pin.
pub const RECENT_DOWNLOADS_SCOPE: &str = "recent-downloads";

/// Tracks ordered by their added timestamp, newest first, capped at 50.
pub fn recent_downloads(snapshot: &LibrarySnapshot) -> Vec<&luno_core::contracts::types::Track> {
    let mut tracks: Vec<_> = snapshot.tracks.iter().filter(|track| track.added_ms.is_some()).collect();
    tracks.sort_by(|left, right| right.added_ms.cmp(&left.added_ms).then_with(|| left.id.0.cmp(&right.id.0)));
    tracks.truncate(50);
    tracks
}

pub fn scopes(snapshot: &LibrarySnapshot) -> Vec<ScopeEntry> {
    let mut entries = vec![
        ScopeEntry {
            id: ALL_SCOPE.into(),
            name: "All Music".into(),
            count: snapshot.tracks.len(),
        },
        ScopeEntry {
            id: FAVORITES_SCOPE.into(),
            name: "Favorites".into(),
            count: snapshot.tracks.iter().filter(|track| track.favorite).count(),
        },
    ];
    if let Some(unsorted) = snapshot.playlists.iter().find(|playlist| playlist.name.eq_ignore_ascii_case("unsorted")) {
        entries.push(ScopeEntry { id: UNSORTED_SCOPE.into(), name: "Unsorted".into(), count: unsorted.ordered_track_ids.len() });
    }
    let downloaded = recent_downloads(snapshot);
    if !downloaded.is_empty() {
        entries.push(ScopeEntry {
            id: RECENT_DOWNLOADS_SCOPE.into(),
            name: "Recently downloaded".into(),
            count: downloaded.len(),
        });
    }
    let mut playlists: Vec<ScopeEntry> = snapshot
        .playlists
        .iter()
        .filter(|playlist| !playlist.name.eq_ignore_ascii_case("unsorted"))
        .map(|playlist| ScopeEntry {
            id: playlist.id.0.clone(),
            name: playlist.name.clone(),
            count: playlist.ordered_track_ids.len(),
        })
        .collect();
    playlists.sort_by_key(|left| left.name.to_lowercase());
    entries.extend(playlists);

    // Albums are derived groups over track metadata (worked on by the web
    // shell's album chips); ids are `album:<name>`.
    let mut albums: Vec<(String, usize)> = Vec::new();
    for album in snapshot.tracks.iter().filter_map(|track| track.album.as_deref()) {
        let album = album.trim();
        if album.is_empty() {
            continue;
        }
        match albums.iter_mut().find(|(name, _)| name == album) {
            Some((_, count)) => *count += 1,
            None => albums.push((album.to_string(), 1)),
        }
    }
    albums.sort_by_key(|left| left.0.to_lowercase());
    entries.extend(albums.into_iter().map(|(name, count)| ScopeEntry {
        id: format!("{ALBUM_PREFIX}{name}"),
        name,
        count,
    }));
    entries
}

/// Rows for a scope id. Unknown ids (deleted playlist) yield an empty list
/// rather than falling back to All Music.
pub fn rows_for_scope(snapshot: &LibrarySnapshot, scope: &str) -> Vec<RowData> {
    if scope == ALL_SCOPE {
        return track_rows(snapshot);
    }
    if scope == FAVORITES_SCOPE {
        return snapshot.tracks.iter().filter(|track| track.favorite).map(row_for).collect();
    }
    if scope == RECENT_DOWNLOADS_SCOPE {
        return recent_downloads(snapshot).into_iter().map(row_for).collect();
    }
    if scope == UNSORTED_SCOPE {
        return snapshot
            .playlists
            .iter()
            .find(|playlist| playlist.name.eq_ignore_ascii_case("unsorted"))
            .map(|playlist| {
                let by_id: std::collections::HashMap<&str, &luno_core::contracts::types::Track> =
                    snapshot.tracks.iter().map(|track| (track.id.0.as_str(), track)).collect();
                playlist
                    .ordered_track_ids
                    .iter()
                    .filter_map(|id| by_id.get(id.0.as_str()).copied())
                    .map(row_for)
                    .collect()
            })
            .unwrap_or_default();
    }
    if let Some(album) = scope.strip_prefix(ALBUM_PREFIX) {
        return snapshot
            .tracks
            .iter()
            .filter(|track| track.album.as_deref().map(str::trim) == Some(album))
            .map(row_for)
            .collect();
    }
    let Some(playlist) = snapshot.playlists.iter().find(|playlist| playlist.id.0 == scope) else {
        return Vec::new();
    };
    let by_id: std::collections::HashMap<&str, &luno_core::contracts::types::Track> =
        snapshot.tracks.iter().map(|track| (track.id.0.as_str(), track)).collect();
    playlist
        .ordered_track_ids
        .iter()
        .filter_map(|id| by_id.get(id.0.as_str()).copied())
        .map(row_for)
        .collect()
}

/// Same deterministic scope gradient as the web shell (hash of the display
/// name, mod 10), returned as start/end RGB pairs in order.
pub fn scope_gradient(name: &str) -> usize {
    let mut hash: u32 = 0;
    for character in name.chars() {
        hash = hash.wrapping_mul(31).wrapping_add(character as u32);
    }
    (hash % 10) as usize
}

pub const SCOPE_GRADIENTS: [((u8, u8, u8), (u8, u8, u8)); 10] = [
    ((0x1d, 0xb9, 0x54), (0x15, 0x8a, 0x3e)),
    ((0x4c, 0x8b, 0xf5), (0x2d, 0x46, 0xb9)),
    ((0xe9, 0x14, 0x29), (0xa0, 0x0d, 0x1c)),
    ((0xff, 0x55, 0x00), (0xb3, 0x3c, 0x00)),
    ((0x9b, 0x59, 0xb6), (0x6c, 0x34, 0x83)),
    ((0x1a, 0xbc, 0x9c), (0x14, 0x8f, 0x77)),
    ((0xf3, 0x9c, 0x12), (0xb7, 0x77, 0x0d)),
    ((0xe7, 0x4c, 0x3c), (0x92, 0x2b, 0x21)),
    ((0x2e, 0xcc, 0x71), (0x1a, 0x7a, 0x43)),
    ((0x34, 0x98, 0xdb), (0x1a, 0x52, 0x76)),
];

/// Applies the scope's hero gradient (display name drives the hash, as in the
/// web shell, so the same playlist always keeps its colour).
pub fn apply_scope_gradient(
    ui: &crate::MainWindow,
    snapshot: &luno_core::contracts::types::LibrarySnapshot,
    scope: &str,
) {
    let name = scopes(snapshot)
        .into_iter()
        .find(|entry| entry.id == scope)
        .map(|entry| entry.name)
        .unwrap_or_else(|| scope.to_string());
    let ((sr, sg, sb), (er, eg, eb)) = SCOPE_GRADIENTS[scope_gradient(&name)];
    ui.set_hero_start(slint::Color::from_rgb_u8(sr, sg, sb));
    ui.set_hero_end(slint::Color::from_rgb_u8(er, eg, eb));
}

/// Local-time greeting for the Home page ("Good morning" etc.).
pub fn home_greeting() -> String {
    let hour = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            19
        } else {
            tm.tm_hour
        }
    };
    match hour {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
    .to_string()
}

/// "m:ss", or "-" when the duration is unknown.
pub fn format_duration(ms: Option<u64>) -> String {
    match ms {
        Some(ms) if ms > 0 => {
            let seconds = ms / 1000;
            format!("{}:{:02}", seconds / 60, seconds % 60)
        }
        _ => "-".into(),
    }
}

/// "Mon D, YYYY" from a Unix-epoch millisecond timestamp (UTC), or "-".
pub fn format_added(ms: Option<u64>) -> String {
    let Some(ms) = ms else { return "-".into() };
    let days = (ms / 86_400_000) as i64;
    let (year, month, day) = civil_from_days(days);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {}, {}", MONTHS[(month - 1) as usize], day, year)
}

/// Howard Hinnant's days-to-civil date algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

/// Up to `limit` track ids from a scope, for sidebar/card mosaics. Cheaper than
/// building full rows: it stops at the limit instead of cloning every track.
pub fn scope_sample_ids(snapshot: &luno_core::contracts::types::LibrarySnapshot, scope: &str, limit: usize) -> Vec<String> {
    let take = |iter: &mut dyn Iterator<Item = &luno_core::contracts::types::Track>| -> Vec<String> {
        iter.take(limit).map(|track| track.id.0.clone()).collect()
    };
    if scope == ALL_SCOPE {
        return take(&mut snapshot.tracks.iter());
    }
    if scope == FAVORITES_SCOPE {
        return take(&mut snapshot.tracks.iter().filter(|track| track.favorite));
    }
    if scope == RECENT_DOWNLOADS_SCOPE {
        return recent_downloads(snapshot).into_iter().take(limit).map(|track| track.id.0.clone()).collect();
    }
    if scope == UNSORTED_SCOPE {
        return snapshot
            .playlists
            .iter()
            .find(|playlist| playlist.name.eq_ignore_ascii_case("unsorted"))
            .map(|playlist| playlist.ordered_track_ids.iter().take(limit).map(|id| id.0.clone()).collect())
            .unwrap_or_default();
    }
    if let Some(album) = scope.strip_prefix(ALBUM_PREFIX) {
        return take(&mut snapshot.tracks.iter().filter(|track| track.album.as_deref().map(str::trim) == Some(album)));
    }
    snapshot
        .playlists
        .iter()
        .find(|playlist| playlist.id.0 == scope)
        .map(|playlist| playlist.ordered_track_ids.iter().take(limit).map(|id| id.0.clone()).collect())
        .unwrap_or_default()
}

/// Load the user's live settings (`~/.luno_config.json`) so favorites,
/// volume and the configured music root match the Tauri app, then scan.
/// An explicit `music_root` (CLI/env) overrides the configured one.
pub fn bootstrap(music_root: Option<PathBuf>) -> Result<Arc<AppState>, String> {
    bootstrap_with(music_root, true)
}

/// Bootstrap without requiring a library root: a first run (or a broken
/// config) opens the window with onboarding instead of exiting.
pub fn bootstrap_windowed() -> Result<Arc<AppState>, String> {
    bootstrap_with(None, false)
}

fn bootstrap_with(music_root: Option<PathBuf>, require_root: bool) -> Result<Arc<AppState>, String> {
    if let Some(root) = music_root.as_ref() {
        if !root.is_dir() {
            return Err(format!("music root is not a directory: {}", root.display()));
        }
    }
    // `LUNO_PREVIEW_DIR` keeps the disposable preview store out of `$HOME`
    // for CI/sandboxed runs (the app itself uses the engine default).
    let state = match std::env::var_os("LUNO_PREVIEW_DIR") {
        Some(dir) => {
            let store = luno_core::preview::assets::PreviewAssetStore::at(PathBuf::from(dir))
                .map_err(|error| format!("preview store: {error:?}"))?;
            AppState::with_preview_store(store, 8)
        }
        None => AppState::new(8),
    };
    if let Some(dir) = managed_bin_dir() {
        state.set_bundle_helper(Some(dir.join("luno-download-helper")));
        state.set_preview_toolchain(Some(dir.join("luno-download-helper")), Some(dir.join("ffmpeg")));
        // Video staging needs a disposable store plus the yt-dlp/ffmpeg pair.
        // `LUNO_VIDEO_DIR` keeps it out of `$HOME` for CI/sandboxed runs.
        let video_root = std::env::var_os("LUNO_VIDEO_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| app_data_dir().unwrap_or_else(std::env::temp_dir).join("videos"));
        state.set_video_runtime(video_root, Some(dir.join("yt-dlp")), Some(dir.clone()));
        // One long-lived yt-dlp worker (same as the Tauri shell) keeps video
        // staging from paying the multi-second CLI startup per request.
        luno_core::process::ytdlp_worker::configure(luno_core::process::ytdlp_worker::YtdlpWorker::discover(Some(&dir)));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let envelope = CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "native-load-settings".into(),
            command: Command::LoadSettings { home: PathBuf::from(home).display().to_string() },
        };
        if let Err(error) = state.dispatch(envelope) {
            eprintln!("[luno-native] settings load skipped: {error:?}");
        }
    }
    if let Some(root) = music_root {
        state.set_scan_roots(vec![root]);
    }
    if state.scan_roots().is_empty() {
        if require_root {
            return Err("no music root configured: pass --music-root <path> or set one in Settings".into());
        }
        return Ok(Arc::new(state));
    }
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

/// `m:ss` label for the transport (hours are shown only when needed).
pub fn mmss(ms: u64) -> String {
    let total = ms / 1000;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Data directory per platform convention. Kept pure so the non-host
/// branches are testable from a single macOS CI run.
pub fn data_dir_for(
    platform: &str,
    home: &std::path::Path,
    appdata: Option<&std::path::Path>,
    xdg: Option<&std::path::Path>,
) -> PathBuf {
    match platform {
        "macos" => home.join("Library/Application Support/com.ty.luno"),
        "windows" => appdata
            .map(|dir| dir.join("com.ty.luno"))
            .unwrap_or_else(|| home.join("AppData/Roaming/com.ty.luno")),
        "linux" => xdg
            .map(|dir| dir.join("com.ty.luno"))
            .unwrap_or_else(|| home.join(".local/share/com.ty.luno")),
        _ => home.join(".luno"),
    }
}

/// Per-OS application data directory. macOS matches the Tauri app so the
/// native shell reads the same config, key and caches.
pub fn app_data_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    };
    Some(data_dir_for(
        platform,
        &home,
        std::env::var_os("APPDATA").map(PathBuf::from).as_deref(),
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).as_deref(),
    ))
}

/// Managed media binaries (luno-download-helper, yt-dlp, ffmpeg/ffprobe).
/// Dev builds read `src-tauri/resources/bin`; a packaged app reads the
/// bundle's `Resources/bin`. `LUNO_BIN_DIR` overrides both.
pub fn managed_bin_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(explicit) = std::env::var_os("LUNO_BIN_DIR") {
        candidates.push(PathBuf::from(explicit));
    }
    // A packaged app must use its OWN resources; the repo path is a dev fallback.
    if let Ok(executable) = std::env::current_exe() {
        if let Some(macos) = executable.parent() {
            candidates.push(macos.join("../Resources/bin"));
        }
    }
    candidates.push(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src-tauri/resources/bin"));
    candidates
        .into_iter()
        .find(|dir| dir.join("luno-download-helper").is_file())
}

/// Download destination basename. Path separators and control characters are
/// replaced so a provider-supplied title can never escape the playlist folder.
pub fn download_filename(artist: &str, title: &str) -> String {
    let clean = |value: &str| -> String {
        value
            .trim()
            .chars()
            .map(|character| if character.is_control() || matches!(character, '/' | '\\' | ':') { '-' } else { character })
            .collect::<String>()
            .trim()
            .to_string()
    };
    let artist = clean(artist);
    let title = clean(title);
    match (artist.is_empty(), title.is_empty()) {
        (true, true) => "download.m4a".into(),
        (true, false) => format!("{title}.m4a"),
        (false, true) => format!("{artist}.m4a"),
        (false, false) => format!("{artist} - {title}.m4a"),
    }
}

/// Playlist-sync review payloads (path-free JSON from the engine).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SyncSummaryEntry {
    pub playlist_id: String,
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
    pub unresolved_count: u32,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SyncLocalMatch {
    pub track_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SyncIssue {
    pub video_id: String,
    pub title: String,
    #[serde(default)]
    pub channel: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub retry_pending: bool,
    #[serde(default)]
    pub local_matches: Vec<SyncLocalMatch>,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SyncEntries<T> {
    pub entries: Vec<T>,
}

/// One row of an imported CSV (Exportify-style headers or plain rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvRow {
    pub artist: Option<String>,
    pub title: String,
    pub url: Option<String>,
}

/// Parse a CSV into download rows. Header names are matched loosely
/// (`track name`/`title`, `artist`, `uri`/`url`); rows without a title and
/// without a URL are skipped.
pub fn parse_csv(text: &str) -> Vec<CsvRow> {
    let records: Vec<Vec<String>> = text.lines().filter(|line| !line.trim().is_empty()).map(csv_fields).collect();
    let Some(header) = records.first() else { return Vec::new() };
    let normalized: Vec<String> = header.iter().map(|cell| cell.trim().to_lowercase()).collect();
    let column = |needles: &[&str]| normalized.iter().position(|cell| needles.iter().any(|needle| cell.contains(needle)));
    let title_column = column(&["track name", "title", "song"]);
    let artist_column = column(&["artist"]);
    let url_column = column(&["uri", "url", "link"]);
    let Some(title_column) = title_column else {
        // No recognizable header: treat each row as `title[,artist]`.
        return records
            .iter()
            .filter_map(|cells| {
                let title = cells.first()?.trim();
                (!title.is_empty()).then(|| CsvRow {
                    title: title.to_string(),
                    artist: cells.get(1).map(|artist| artist.trim().to_string()).filter(|artist| !artist.is_empty()),
                    url: None,
                })
            })
            .collect();
    };
    records
        .iter()
        .skip(1)
        .filter_map(|cells| {
            let title = cells.get(title_column)?.trim().to_string();
            let artist = artist_column.and_then(|column| cells.get(column)).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
            let url = url_column.and_then(|column| cells.get(column)).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
            if title.is_empty() && url.is_none() {
                return None;
            }
            Some(CsvRow { artist, title, url })
        })
        .collect()
}

/// Minimal RFC-4180 field splitter: quoted fields may contain commas and
/// doubled quotes.
fn csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            }
            '"' => quoted = true,
            ',' if !quoted => {
                fields.push(std::mem::take(&mut field));
            }
            other => field.push(other),
        }
    }
    fields.push(field);
    fields
}

/// Download source for a CSV row: a real media URL when the row carries one,
/// otherwise a YouTube search for the artist/title. Spotify references are not
/// downloadable sources.
pub fn csv_source(row: &CsvRow) -> Option<String> {
    if let Some(url) = row.url.as_deref() {
        let url = url.trim();
        if url.to_ascii_lowercase().starts_with("http") && !url.to_ascii_lowercase().contains("spotify.com") {
            return Some(url.to_string());
        }
        if url.to_ascii_lowercase().starts_with("ytsearch") {
            return Some(url.to_string());
        }
    }
    let query = [row.artist.as_deref().unwrap_or(""), row.title.as_str()]
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!query.is_empty()).then(|| format!("ytsearch1:{query}"))
}

/// One queued download: provider source, absolute destination, display label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDownload {
    pub source: String,
    pub destination: String,
    pub label: String,
}

/// CSV rows -> download entries, in row order. Rows that produce no source are
/// skipped; names use the same sanitizer as search downloads.
pub fn csv_downloads(rows: &[CsvRow], directory: &std::path::Path) -> Vec<PendingDownload> {
    rows.iter()
        // A row with neither a title nor a URL is not a song; an artist alone
        // would otherwise turn into "ytsearch1:Artist".
        .filter(|row| !(row.title.trim().is_empty() && row.url.is_none()))
        .filter_map(|row| {
            let source = csv_source(row)?;
            let artist = row.artist.as_deref().unwrap_or("");
            let filename = download_filename(artist, &row.title);
            let label = if artist.trim().is_empty() {
                row.title.clone()
            } else {
                format!("{} - {}", artist.trim(), row.title)
            };
            Some(PendingDownload {
                source,
                destination: directory.join(filename).display().to_string(),
                label,
            })
        })
        .collect()
}

/// Validated URLs -> download entries, named from the URL's last path segment.
pub fn url_downloads(urls: &[String], directory: &std::path::Path) -> Vec<PendingDownload> {
    urls.iter()
        .enumerate()
        .map(|(index, url)| {
            let filename = url_download_filename(url, index);
            PendingDownload {
                source: url.clone(),
                destination: directory.join(&filename).display().to_string(),
                label: filename,
            }
        })
        .collect()
}

/// Filename for a URL-batch download: the URL's last path segment (query and
/// fragment stripped), sanitized like any other destination name. Falls back to
/// a positional name when the URL has no usable segment.
pub fn url_download_filename(url: &str, index: usize) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let segment = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().trim();
    if segment.is_empty() {
        return format!("download-{}.m4a", index + 1);
    }
    let stem = segment.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(segment);
    if stem.is_empty() || stem == "." || stem == ".." {
        return format!("download-{}.m4a", index + 1);
    }
    let name = download_filename("", stem);
    if name == "download.m4a" {
        format!("download-{}.m4a", index + 1)
    } else {
        name
    }
}

/// Canonical preview/save key for a recommendation, matching
/// `previewKey()` in the web contracts and `PreviewAssetStore::safe_key`.
pub fn preview_key(artist: &str, title: &str) -> String {
    luno_core::preview::assets::safe_key(&format!("{}-{}", artist.trim(), title.trim())).unwrap_or_default()
}

/// One recommendation returned by the engine's Discover command.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Recommendation {
    pub artist: String,
    pub title: String,
    pub match_score: f64,
    #[serde(default)]
    pub artwork_url: Option<String>,
}

/// Preview seeds for the current recommendation set: trimmed, non-empty,
/// de-duplicated by key, in the order the recommendations were shown.
pub fn preview_seeds(recommendations: &[Recommendation]) -> Vec<luno_core::contracts::types::PreviewSeed> {
    let mut seen = std::collections::HashSet::new();
    recommendations
        .iter()
        .filter_map(|item| {
            let artist = item.artist.trim();
            let title = item.title.trim();
            if artist.is_empty() || title.is_empty() {
                return None;
            }
            let key = preview_key(artist, title);
            if !seen.insert(key) {
                return None;
            }
            Some(luno_core::contracts::types::PreviewSeed { artist: artist.to_string(), title: title.to_string() })
        })
        .collect()
}

/// Estimated video position from the decoder's start offset and wall clock.
pub fn estimate_video_position(start_ms: u64, elapsed_ms: u64) -> u64 {
    start_ms.saturating_add(elapsed_ms)
}

/// Restart the decoder when the picture and the audio disagree by more than
/// two seconds (a seek, a long stall, or a stale decode).
pub fn should_resync(estimated_ms: u64, audible_ms: u64) -> bool {
    estimated_ms.abs_diff(audible_ms) > 2_000
}

/// Adjacent queue index for a move request; `None` at the edges or for an
/// out-of-range row (the engine also validates, this keeps the UI honest).
pub fn reorder_target(index: usize, len: usize, delta: i32) -> Option<usize> {
    if index >= len {
        return None;
    }
    let target = index as i64 + delta as i64;
    if target < 0 || target as usize >= len || target as usize == index {
        return None;
    }
    Some(target as usize)
}

/// Artist/album membership: the row's displayed value, case-insensitive.
pub fn collection_matches(kind: &str, value: &str, row: &RowData) -> bool {
    match kind {
        "artist" => row.artist.eq_ignore_ascii_case(value),
        "album" => row.album.eq_ignore_ascii_case(value),
        _ => false,
    }
}

/// Compact candidate label for the artwork manager: release · artist · year,
/// with the match score appended.
pub fn candidate_label(candidate: &luno_core::library::artwork_search::ArtworkCandidate) -> String {
    let mut parts = Vec::new();
    for value in [Some(candidate.release.as_str()), Some(candidate.artist.as_str())].into_iter().flatten() {
        let value = value.trim();
        if !value.is_empty() {
            parts.push(value.to_string());
        }
    }
    if let Some(year) = candidate.year.as_deref().map(str::trim).filter(|year| !year.is_empty()) {
        parts.push(year.to_string());
    }
    format!("{} · {}%", parts.join(" · "), candidate.score)
}

/// Human-readable job detail: current item and the finalizing phase, so a
/// 95–97% job cannot look stalled.
pub fn job_detail(job: &luno_core::contracts::types::DownloadJob) -> String {
    let mut parts = Vec::new();
    if let Some(item) = job.current_item.as_deref().map(str::trim).filter(|item| !item.is_empty()) {
        parts.push(item.to_string());
    }
    if job.phase == Some(luno_core::contracts::types::DownloadPhase::Finalizing) {
        parts.push("finalizing".to_string());
    }
    parts.join(" · ")
}

pub fn job_terminal(state: luno_core::contracts::types::JobState) -> bool {
    matches!(
        state,
        luno_core::contracts::types::JobState::Succeeded
            | luno_core::contracts::types::JobState::Failed
            | luno_core::contracts::types::JobState::Cancelled
    )
}

pub fn job_retryable(state: luno_core::contracts::types::JobState) -> bool {
    matches!(
        state,
        luno_core::contracts::types::JobState::Failed | luno_core::contracts::types::JobState::Cancelled
    )
}

/// Human-readable Discover-mode status from the engine snapshot.
pub fn discover_status(enabled: bool, ready: usize, window: usize, queued: usize) -> String {
    if !enabled {
        return String::new();
    }
    format!("Discover mode · {ready}/{window} ready · {queued} queued")
}

/// Preferences persisted in `$HOME/.luno_config.json` (the file the engine
/// reads and writes). Only the fields the native settings pane exposes.
#[derive(Debug, Clone, PartialEq)]
pub struct Preferences {
    pub music_root: Option<String>,
    pub volume: Option<f32>,
    pub auto_discovery: bool,
    pub global_keys: bool,
    pub video_mode: bool,
    pub youtube_cookies_browser: Option<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            music_root: None,
            volume: None,
            auto_discovery: false,
            global_keys: true,
            video_mode: false,
            youtube_cookies_browser: None,
        }
    }
}

pub fn load_preferences(home: &std::path::Path) -> Preferences {
    let Ok(bytes) = std::fs::read(home.join(".luno_config.json")) else { return Preferences::default() };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return Preferences::default() };
    Preferences {
        music_root: value.get("music_root").and_then(|root| root.as_str()).map(str::to_owned),
        volume: value.get("volume").and_then(|volume| volume.as_f64()).map(|volume| volume as f32),
        auto_discovery: value.get("auto_discovery").and_then(|flag| flag.as_bool()).unwrap_or(false),
        global_keys: value.get("global_keys").and_then(|flag| flag.as_bool()).unwrap_or(true),
        video_mode: value.get("video_mode").and_then(|flag| flag.as_bool()).unwrap_or(false),
        youtube_cookies_browser: value
            .get("youtube_cookies_browser")
            .and_then(|browser| browser.as_str())
            .map(str::to_owned),
    }
}

/// Settings text → `youtube_cookies_browser` payload. Empty means "leave
/// unchanged" (the engine treats `None` that way); `none` explicitly clears.
pub fn cookie_browser_choice(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        None
    } else if input.eq_ignore_ascii_case("none") {
        Some("none".into())
    } else {
        Some(input.to_ascii_lowercase())
    }
}

/// Track metadata used for now-playing surfaces (title/artist/album).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
}

/// Platform-neutral now-playing payload; the macOS shell maps it into
/// `luno_core::media_keys::NowPlaying`.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaSnapshot {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: f64,
    pub elapsed_secs: f64,
    pub playing: bool,
}

pub fn media_snapshot(meta: Option<&TrackMeta>, duration_ms: u64, position_ms: u64, playing: bool) -> MediaSnapshot {
    let meta = meta.cloned().unwrap_or_default();
    MediaSnapshot {
        title: meta.title,
        artist: meta.artist,
        album: meta.album,
        duration_secs: duration_ms as f64 / 1000.0,
        elapsed_secs: position_ms as f64 / 1000.0,
        playing,
    }
}

/// Republish when the track or play state changes, or the position drifted at
/// least 5 s (the system interpolates between updates).
pub fn should_republish(previous: Option<&(String, bool, u64)>, track_id: &str, playing: bool, position_ms: u64) -> bool {
    match previous {
        None => true,
        Some((last_id, last_playing, last_position)) => {
            last_id != track_id || *last_playing != playing || last_position.abs_diff(position_ms) >= 5_000
        }
    }
}

/// One entry in the queue panel. `current` marks the audible queue position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueRowData {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub current: bool,
}

/// Queue rows resolved against a library lookup (`id -> title/artist`). Ids
/// missing from the library (transient/removed tracks) still render, using the
/// id as the title so the queue never silently drops entries.
pub fn queue_rows(
    queue: &[TrackId],
    lookup: &std::collections::HashMap<String, (String, String)>,
    current: Option<usize>,
) -> Vec<QueueRowData> {
    queue
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let (title, artist) = lookup.get(&id.0).cloned().unwrap_or_else(|| (id.0.clone(), String::new()));
            QueueRowData { id: id.0.clone(), title, artist, current: current == Some(index) }
        })
        .collect()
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
    fn scopes_expose_virtual_and_playlist_entries_in_name_order() {
        let snapshot = LibrarySnapshot {
            version: CONTRACT_VERSION,
            generation: Generation(2),
            tracks: vec![
                track("a", "Zed", Some("A"), None),
                track("b", "Alpha", Some("B"), None),
            ],
            playlists: vec![
                luno_core::contracts::types::Playlist {
                    id: luno_core::contracts::types::PlaylistId("p-zed".into()),
                    name: "Zed Mix".into(),
                    path: Some("/music/Zed Mix".into()),
                    url: None,
                    ordered_track_ids: vec![TrackId("b".into())],
                },
                luno_core::contracts::types::Playlist {
                    id: luno_core::contracts::types::PlaylistId("p-unsorted".into()),
                    name: "Unsorted".into(),
                    path: Some("/music/Unsorted".into()),
                    url: None,
                    ordered_track_ids: vec![TrackId("a".into())],
                },
                luno_core::contracts::types::Playlist {
                    id: luno_core::contracts::types::PlaylistId("p-alpha".into()),
                    name: "Alpha Mix".into(),
                    path: Some("/music/Alpha Mix".into()),
                    url: None,
                    ordered_track_ids: vec![TrackId("a".into())],
                },
            ],
        };
        let entries = scopes(&snapshot);
        let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, vec!["all", "favorites", "unsorted", "p-alpha", "p-zed"]);
        assert_eq!(entries[0].count, 2);
        assert_eq!(entries[3].count, 1);
    }

    #[test]
    fn scope_rows_follow_favorites_and_playlist_order() {
        let snapshot = LibrarySnapshot {
            version: CONTRACT_VERSION,
            generation: Generation(3),
            tracks: vec![
                track("a", "Zed", None, None),
                track("b", "Alpha", None, None),
            ],
            playlists: vec![luno_core::contracts::types::Playlist {
                id: luno_core::contracts::types::PlaylistId("p".into()),
                name: "P".into(),
                path: None,
                url: None,
                ordered_track_ids: vec![TrackId("b".into()), TrackId("a".into())],
            }],
        };
        let playlist = rows_for_scope(&snapshot, "p");
        assert_eq!(playlist.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["b", "a"]);
        assert!(rows_for_scope(&snapshot, "favorites").is_empty());
        assert!(rows_for_scope(&snapshot, "gone").is_empty());
    }

    #[test]
    fn queue_rows_mark_the_current_entry_and_keep_unknown_ids() {
        let mut lookup = std::collections::HashMap::new();
        lookup.insert("a".to_string(), ("Alpha".to_string(), "Artist A".to_string()));
        let queue = vec![TrackId("a".into()), TrackId("gone".into())];
        let rows = queue_rows(&queue, &lookup, Some(1));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "Alpha");
        assert!(!rows[0].current);
        assert_eq!(rows[1].title, "gone", "unknown ids stay visible");
        assert!(rows[1].current);
    }

    #[test]
    fn search_folds_accents_case_and_quotes() {
        let rows = vec![
            RowData { id: "a".into(), title: "L’Indécis".into(), artist: "Artist".into(), album: "LP".into(), favorite: false, added_ms: None, duration_ms: None },
            RowData { id: "b".into(), title: "Other".into(), artist: "Décis".into(), album: String::new(), favorite: false, added_ms: None, duration_ms: None },
        ];
        assert_eq!(filter_rows(&rows, "l'indecis").len(), 1);
        assert_eq!(filter_rows(&rows, "DECIS").len(), 2);
        assert!(filter_rows(&rows, "missing").is_empty());
        assert_eq!(filter_rows(&rows, "").len(), 2);
    }

    #[test]
    fn precomputed_search_keys_match_filter_rows_exactly() {
        let rows = vec![
            RowData { id: "a".into(), title: "L’Indécis".into(), artist: "Bonobo".into(), album: "Migration".into(), favorite: false, added_ms: None, duration_ms: None },
            RowData { id: "b".into(), title: "Kong — Radio Edit".into(), artist: "Bonobo".into(), album: "Black Sands".into(), favorite: false, added_ms: None, duration_ms: None },
            RowData { id: "c".into(), title: "Rüfüs Du Sol".into(), artist: "Tycho".into(), album: "Awake".into(), favorite: false, added_ms: None, duration_ms: None },
            RowData { id: "d".into(), title: "Ünïcode  Ø".into(), artist: String::new(), album: String::new(), favorite: false, added_ms: None, duration_ms: None },
        ];
        let keys = SearchKeys::from_rows(&rows);
        assert_eq!(keys.len(), rows.len());
        for query in ["", "  ", "l'indecis", "DECIS", "kong radio", "KONG — RADIO", "rufus", "ünïcode", "o", "zzz", "bonobo migration", "  awake  ", "\u{0301}"] {
            let expected: Vec<u32> = filter_rows(&rows, query).iter().map(|row| rows.iter().position(|candidate| candidate.id == row.id).unwrap() as u32).collect();
            let mut matched = Vec::new();
            keys.matching_indices(&normalize_filter_text(query), &mut matched);
            assert_eq!(matched, expected, "query {query:?}");
        }
    }

    #[test]
    fn sort_orders_titles_dates_and_durations_with_missing_last() {
        let row = |id: &str, title: &str, added: Option<u64>, duration: Option<u64>| RowData {
            id: id.into(),
            title: title.into(),
            artist: String::new(),
            album: String::new(),
            favorite: false,
            added_ms: added,
            duration_ms: duration,
        };
        let mut rows = vec![row("b", "Beta", Some(20), Some(200)), row("a", "Alpha", None, None), row("c", "Gamma", Some(10), Some(100))];
        sort_rows(&mut rows, SortKey::Title);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["a", "b", "c"]);
        sort_rows(&mut rows, SortKey::RecentlyAdded);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["b", "c", "a"]);
        sort_rows(&mut rows, SortKey::OldestAdded);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["c", "b", "a"]);
        sort_rows(&mut rows, SortKey::Duration);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["c", "b", "a"]);
        sort_rows(&mut rows, SortKey::LongestDuration);
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), vec!["b", "c", "a"]);
    }

    #[test]
    fn album_and_unsorted_scopes_group_tracks() {
        let snapshot = LibrarySnapshot {
            version: CONTRACT_VERSION,
            generation: Generation(4),
            tracks: vec![
                Track { album: Some("LP".into()), ..track("a", "Zed", None, None) },
                Track { album: Some("LP".into()), ..track("b", "Alpha", None, None) },
                track("c", "Loose", None, None),
            ],
            playlists: vec![luno_core::contracts::types::Playlist {
                id: luno_core::contracts::types::PlaylistId("p-unsorted".into()),
                name: "Unsorted".into(),
                path: Some("/music/Unsorted".into()),
                url: None,
                ordered_track_ids: vec![TrackId("c".into())],
            }],
        };
        assert_eq!(rows_for_scope(&snapshot, "album:LP").len(), 2);
        assert_eq!(rows_for_scope(&snapshot, "unsorted").len(), 1);
        assert!(scopes(&snapshot).iter().any(|entry| entry.id == "album:LP" && entry.count == 2));
    }

    #[test]
    fn queue_moves_stay_inside_the_queue() {
        assert_eq!(reorder_target(0, 3, -1), None, "cannot move above the head");
        assert_eq!(reorder_target(2, 3, 1), None, "cannot move past the tail");
        assert_eq!(reorder_target(1, 3, -1), Some(0));
        assert_eq!(reorder_target(1, 3, 1), Some(2));
        assert_eq!(reorder_target(5, 3, 1), None, "stale index");
        assert_eq!(reorder_target(1, 3, 0), None, "no-op is not a move");
    }

    #[test]
    fn collection_membership_is_case_insensitive_and_kind_scoped() {
        let row = RowData { id: "t1".into(), title: "Song".into(), artist: "Bonobo".into(), album: "Black Sands".into(), favorite: false, added_ms: None, duration_ms: None };
        assert!(collection_matches("artist", "bonobo", &row));
        assert!(collection_matches("album", "BLACK SANDS", &row));
        assert!(!collection_matches("album", "Bonobo", &row), "an artist is not an album");
        assert!(!collection_matches("label", "Bonobo", &row), "unknown kinds never match");
    }

    #[test]
    fn data_directories_follow_platform_conventions() {
        let home = PathBuf::from("/home/me");
        let appdata = PathBuf::from("/home/me/AppData/Roaming");
        let xdg = PathBuf::from("/home/me/.local/share");
        assert_eq!(
            data_dir_for("macos", &home, Some(&appdata), Some(&xdg)),
            PathBuf::from("/home/me/Library/Application Support/com.ty.luno")
        );
        assert_eq!(data_dir_for("windows", &home, Some(&appdata), None), PathBuf::from("/home/me/AppData/Roaming/com.ty.luno"));
        assert_eq!(data_dir_for("windows", &home, None, None), PathBuf::from("/home/me/AppData/Roaming/com.ty.luno"));
        assert_eq!(data_dir_for("linux", &home, None, Some(&xdg)), PathBuf::from("/home/me/.local/share/com.ty.luno"));
        assert_eq!(data_dir_for("linux", &home, None, None), PathBuf::from("/home/me/.local/share/com.ty.luno"));
        assert_eq!(data_dir_for("other", &home, None, None), PathBuf::from("/home/me/.luno"));
    }

    #[test]
    fn sync_review_payloads_parse_from_engine_json() {
        let summary: SyncEntries<SyncSummaryEntry> = serde_json::from_value(serde_json::json!({
            "entries": [{"playlist_id": "p1", "name": "Mix", "url": "https://youtube.test/list", "unresolved_count": 2}]
        }))
        .expect("summary parses");
        assert_eq!(summary.entries.len(), 1);
        assert_eq!(summary.entries[0].unresolved_count, 2);

        let issues: SyncEntries<SyncIssue> = serde_json::from_value(serde_json::json!({
            "entries": [{
                "video_id": "v1", "title": "Song", "channel": "Chan", "reason": "unavailable",
                "retry_pending": false,
                "local_matches": [{"track_id": "t1", "title": "Song"}],
                "ignored_extra": true
            }]
        }))
        .expect("issues parse");
        assert_eq!(issues.entries[0].local_matches[0].track_id, "t1");
    }

    #[test]
    fn csv_rows_parse_exportify_headers_and_common_shapes() {
        let exportify = "Track URI,Track Name,Artist Name(s),Album Name\n\
https://open.spotify.com/track/1,First Song,Artist One,LP\n\
https://example.test/v,Second Song,\"Artist, Two\",LP\n";
        let rows = parse_csv(exportify);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "First Song");
        assert_eq!(rows[1].artist.as_deref(), Some("Artist, Two"), "quoted commas survive");
        assert_eq!(csv_source(&rows[0]).as_deref(), Some("ytsearch1:Artist One First Song"), "Spotify refs are not sources");
        assert_eq!(csv_source(&rows[1]).as_deref(), Some("https://example.test/v"));

        let headerless = "Alpha\nBeta,Artist B\n";
        let rows = parse_csv(headerless);
        assert_eq!(rows.len(), 2, "headerless rows are all data");
        assert_eq!(rows[1].title, "Beta");
        assert_eq!(rows[1].artist.as_deref(), Some("Artist B"));

        assert!(parse_csv("").is_empty());
    }

    #[test]
    fn csv_and_url_batches_build_ordered_download_entries() {
        let directory = std::path::Path::new("/music/Late night");
        let rows = vec![
            CsvRow { artist: Some(" Bonobo ".into()), title: "Kong".into(), url: None },
            CsvRow { artist: None, title: "Kiara".into(), url: Some("https://example.test/kiara".into()) },
            CsvRow { artist: Some("Nobody".into()), title: "   ".into(), url: None },
        ];
        let entries = csv_downloads(&rows, directory);
        assert_eq!(entries.len(), 2, "a title-less row without a URL is dropped");
        assert_eq!(entries[0].source, "ytsearch1:Bonobo Kong");
        assert_eq!(entries[0].destination, "/music/Late night/Bonobo - Kong.m4a");
        assert_eq!(entries[0].label, "Bonobo - Kong");
        assert_eq!(entries[1].source, "https://example.test/kiara");
        assert_eq!(entries[1].destination, "/music/Late night/Kiara.m4a");
        assert_eq!(entries[1].label, "Kiara");

        let urls = vec!["https://example.test/a".to_string(), "https://example.test/b?list=x".to_string()];
        let entries = url_downloads(&urls, directory);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].source, "https://example.test/a");
        assert_eq!(entries[0].destination, "/music/Late night/a.m4a");
        assert_eq!(entries[1].destination, "/music/Late night/b.m4a");
    }

    #[test]
    fn url_batch_filenames_are_derived_and_sanitized() {
        assert_eq!(url_download_filename("https://example.test/track/abc", 0), "abc.m4a");
        assert_eq!(url_download_filename("https://example.test/a/b/song.mp4?x=1", 1), "song.m4a");
        assert_eq!(url_download_filename("https://example.test/", 2), "example.m4a");
        assert_eq!(url_download_filename("https://example.test/..%2Fescape", 3), "download-4.m4a");
    }

    #[test]
    fn download_filenames_cannot_escape_the_destination() {
        assert_eq!(download_filename("Artist", "Song"), "Artist - Song.m4a");
        assert_eq!(download_filename("", "Song"), "Song.m4a");
        assert_eq!(download_filename("AC/DC", "T.N.T."), "AC-DC - T.N.T..m4a");
        assert_eq!(download_filename("..", "../../escape"), ".. - ..-..-escape.m4a");
        assert!(!download_filename("A", "B\nC").contains('\n'), "control characters are stripped");
        assert_eq!(download_filename("", ""), "download.m4a");
    }

    #[test]
    fn artwork_candidate_labels_are_compact_and_skip_blanks() {
        use luno_core::library::artwork_search::ArtworkCandidate;
        let candidate = ArtworkCandidate {
            candidate_id: "c1".into(),
            source: "musicbrainz".into(),
            release: "LP".into(),
            artist: " Artist ".into(),
            year: Some("1999".into()),
            score: 90,
            exact_match: true,
            artwork_data_url: "data:image/jpeg;base64,x".into(),
        };
        assert_eq!(candidate_label(&candidate), "LP · Artist · 1999 · 90%");
        let blank = ArtworkCandidate { release: " ".into(), artist: String::new(), year: None, score: 40, ..candidate };
        assert_eq!(candidate_label(&blank), " · 40%");
    }

    #[test]
    fn job_detail_and_controls_reflect_job_state() {
        use luno_core::contracts::types::{DownloadJob, DownloadKind, DownloadPhase, Generation, JobId, JobState};
        let mut job = DownloadJob {
            id: JobId("native-dl-1".into()),
            kind: DownloadKind::Single,
            state: JobState::Running,
            track_id: None,
            progress: Some(0.5),
            phase: None,
            current_item: Some("Bonobo - Kong".into()),
            generation: Generation(1),
        };
        assert_eq!(job_detail(&job), "Bonobo - Kong");
        job.phase = Some(DownloadPhase::Finalizing);
        assert_eq!(job_detail(&job), "Bonobo - Kong · finalizing");
        assert!(!job_terminal(job.state));
        assert!(!job_retryable(job.state));

        job.state = JobState::Failed;
        job.current_item = None;
        job.phase = None;
        assert_eq!(job_detail(&job), "");
        assert!(job_terminal(job.state));
        assert!(job_retryable(job.state));
        assert!(job_terminal(JobState::Succeeded));
        assert!(!job_retryable(JobState::Succeeded));
    }

    #[test]
    fn video_sync_restarts_only_on_real_drift() {
        assert_eq!(estimate_video_position(1_000, 500), 1_500);
        assert_eq!(estimate_video_position(0, 0), 0);
        assert!(!should_resync(1_500, 1_800), "small drift is tolerated");
        assert!(should_resync(1_500, 5_000), "a seek forces a restart");
        assert!(should_resync(6_000, 1_000), "a jump back forces a restart");
    }

    #[test]
    fn discover_status_reports_window_readiness() {
        assert_eq!(discover_status(false, 0, 0, 0), "");
        assert_eq!(discover_status(true, 3, 5, 5), "Discover mode · 3/5 ready · 5 queued");
    }

    #[test]
    fn preview_seeds_trim_dedupe_and_skip_empty_entries() {
        let recs = vec![
            Recommendation { artist: " Bonobo ".into(), title: "Kong".into(), match_score: 1.0, artwork_url: None },
            Recommendation { artist: "Bonobo".into(), title: "Kong".into(), match_score: 0.9, artwork_url: None },
            Recommendation { artist: " ".into(), title: "No artist".into(), match_score: 0.5, artwork_url: None },
            Recommendation { artist: "Bonobo".into(), title: "Kiara".into(), match_score: 0.8, artwork_url: None },
        ];
        let seeds = preview_seeds(&recs);
        assert_eq!(seeds.len(), 2, "duplicate key and empty artist are dropped");
        assert_eq!(seeds[0].artist, "Bonobo");
        assert_eq!(seeds[0].title, "Kong");
        assert_eq!(seeds[1].title, "Kiara");
    }

    #[test]
    fn recommendations_deserialize_from_the_engine_payload() {
        let payload = serde_json::json!([
            {"artist": "Bonobo", "title": "Kiara", "match_score": 0.75, "artwork_url": "https://img/x.jpg"},
            {"artist": "Bonobo", "title": "Kong", "match_score": 1.0}
        ]);
        let items: Vec<Recommendation> = serde_json::from_value(payload).expect("engine payload parses");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].artist, "Bonobo");
        assert!((items[0].match_score - 0.75).abs() < 1e-9);
        assert_eq!(items[0].artwork_url.as_deref(), Some("https://img/x.jpg"));
        assert!(items[1].artwork_url.is_none(), "artwork is optional");
    }

    #[test]
    fn preview_keys_match_the_web_contract() {
        assert_eq!(preview_key("Artist", "Song"), "Artist-Song");
        assert_eq!(preview_key("  Björk ", "Jóga"), "Bj_rk-J_ga");
        assert_eq!(preview_key("AC/DC", "T.N.T."), "AC_DC-T_N_T_");
    }

    #[test]
    fn preferences_read_the_live_config_with_safe_defaults() {
        let home = std::env::temp_dir().join(format!("luno-native-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let defaults = load_preferences(&home);
        assert_eq!(defaults.global_keys, true, "media keys default on");
        assert_eq!(defaults.auto_discovery, false);

        std::fs::write(
            home.join(".luno_config.json"),
            br#"{"music_root":"/music","volume":0.35,"auto_discovery":true,"global_keys":false,"video_mode":true,"youtube_cookies_browser":"firefox"}"#,
        )
        .unwrap();
        let loaded = load_preferences(&home);
        assert_eq!(loaded.music_root.as_deref(), Some("/music"));
        assert!((loaded.volume.unwrap() - 0.35).abs() < 1e-6);
        assert!(loaded.auto_discovery);
        assert!(!loaded.global_keys);
        assert!(loaded.video_mode);
        assert_eq!(loaded.youtube_cookies_browser.as_deref(), Some("firefox"));
        assert_eq!(cookie_browser_choice(""), None, "empty leaves the setting alone");
        assert_eq!(cookie_browser_choice(" none ").as_deref(), Some("none"));
        assert_eq!(cookie_browser_choice("Chrome").as_deref(), Some("chrome"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn shell_preferences_agree_with_engine_persisted_settings() {
        use luno_core::contracts::types::SettingsInput;

        let home = std::env::temp_dir().join(format!("luno-native-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let music = home.join("music");
        std::fs::create_dir_all(&music).unwrap();

        let state = luno_core::state::AppState::new(1);
        state
            .dispatch(luno_core::contracts::events::CommandEnvelope {
                version: 1,
                request_id: "native-settings-persist".into(),
                command: luno_core::contracts::events::Command::SaveSettings {
                    home: home.display().to_string(),
                    settings: SettingsInput {
                        music_root: Some(music.display().to_string()),
                        auto_discovery: Some(true),
                        volume: Some(0.42),
                        sleep_timer: None,
                        global_keys: Some(false),
                        favorite_songs: Vec::new(),
                        video_mode: Some(true),
                        youtube_cookies_browser: Some("firefox".into()),
                    },
                },
            })
            .expect("engine persists settings");

        let prefs = load_preferences(&home);
        assert_eq!(prefs.music_root.as_deref(), Some(music.display().to_string().as_str()));
        assert!((prefs.volume.expect("volume") - 0.42).abs() < 1e-6);
        assert!(prefs.auto_discovery);
        assert!(!prefs.global_keys);
        assert!(prefs.video_mode);
        assert_eq!(prefs.youtube_cookies_browser.as_deref(), Some("firefox"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn table_labels_format_durations_and_dates() {
        assert_eq!(format_duration(Some(208_000)), "3:28");
        assert_eq!(format_duration(Some(59_000)), "0:59");
        assert_eq!(format_duration(None), "-");
        assert_eq!(format_duration(Some(0)), "-");

        assert_eq!(format_added(Some(0)), "Jan 1, 1970");
        // 2026-01-01T00:00:00Z
        assert_eq!(format_added(Some(1_767_225_600_000)), "Jan 1, 2026");
        assert_eq!(format_added(None), "-");
    }

    #[test]
    fn media_snapshot_maps_metadata_and_republishes_on_change() {
        let meta = TrackMeta { title: "Song".into(), artist: "Artist".into(), album: "LP".into() };
        let snapshot = media_snapshot(Some(&meta), 208_000, 61_000, true);
        assert_eq!(snapshot.title, "Song");
        assert_eq!(snapshot.artist, "Artist");
        assert!((snapshot.duration_secs - 208.0).abs() < 1e-9);
        assert!((snapshot.elapsed_secs - 61.0).abs() < 1e-9);
        assert!(snapshot.playing);

        let last = ("a".to_string(), true, 61_000u64);
        assert!(!should_republish(Some(&last), "a", true, 62_000), "1 s drift does not republish");
        assert!(should_republish(Some(&last), "a", true, 66_000), "5 s drift republishes");
        assert!(should_republish(Some(&last), "a", false, 62_000), "play state change republishes");
        assert!(should_republish(Some(&last), "b", true, 62_000), "track change republishes");
        assert!(should_republish(None, "a", true, 0));
    }

    #[test]
    fn transport_labels_format_minutes_and_hours() {
        assert_eq!(mmss(0), "0:00");
        assert_eq!(mmss(65_000), "1:05");
        assert_eq!(mmss(3_600_000 + 61_000), "1:01:01");
    }

    #[test]
    fn creating_a_playlist_republishes_the_library_snapshot() {
        use std::time::Instant;
        let root = std::env::temp_dir().join(format!("luno-native-playlist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Unsorted")).unwrap();
        std::fs::write(root.join("Unsorted/Artist - Song.m4a"), b"audio").unwrap();
        let state = bootstrap(Some(root.clone())).expect("bootstrap");
        transport(&state, Command::CreatePlaylist { name: "Native Mix".into() });

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut published = false;
        while Instant::now() < deadline {
            for envelope in state.pending_events() {
                if let luno_core::contracts::events::Event::LibrarySnapshot { snapshot } = &envelope.event {
                    if snapshot.playlists.iter().any(|playlist| playlist.name == "Native Mix") {
                        published = true;
                    }
                }
                state.acknowledge_event(&envelope.event_id);
            }
            if published {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(published, "playlist creation must republish a LibrarySnapshot with the new playlist");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_music_root_is_reported_not_panicked() {
        let result = bootstrap(Some(PathBuf::from("/definitely/not/a/library")));
        let error = result.err().expect("non-directory root must fail");
        assert!(error.contains("not a directory"), "{error}");
    }
}
