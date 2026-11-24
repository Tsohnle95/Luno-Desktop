//! Current/next temporary MP4 staging, isolated from the music library.

use crate::persistence::atomic_write::write_atomic;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot { Current, Next }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageState { NotChecked, Downloading, Ready, Unavailable }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedVideo { pub slot: Slot, pub generation: u64, pub state: StageState, pub path: Option<PathBuf> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageError { Io(String), Cancelled, StaleGeneration, InvalidRoot, InvalidPath, Empty }
impl From<io::Error> for StageError { fn from(e: io::Error) -> Self { Self::Io(e.to_string()) } }

#[derive(Debug, Clone)]
pub struct VideoStage {
    root: PathBuf,
    library_root: Option<PathBuf>,
    generation: u64,
    /// Current-slot file adopted by the previous eviction pass. Kept alongside
    /// the new one so a superseded staging worker that publishes a beat late
    /// still streams an existing file instead of a just-evicted path.
    previous_current: std::sync::Arc<std::sync::Mutex<Option<PathBuf>>>,
}

/// Track identity -> downloaded YouTube id mapping. In production the index is
/// stored beside the music library so it survives app rebuilds and moves with
/// the user's files; MP4s remain a disposable session cache.
///
/// Entries carry a QUALITY TIER: `"high"` (final ≤1080p bytes — also how every
/// pre-tier legacy entry reads) or `"quick"` (the viewable ≤480p first pass whose HD
/// upgrade was interrupted before it could replace the file — app restart,
/// track switch cancelling the upgrade, …). Adoption paths use the tier to
/// decide `needs_upgrade`, so an interrupted quick pass is RE-UPGRADED on the
/// next play instead of being served the quick tier forever.
const CACHE_INDEX_FILE: &str = "index.json";
const LIBRARY_INDEX_FILE: &str = ".luno_video_index.json";

/// Successor prefetches retained by [`VideoStage::evict_after_current`].
/// Matches the video-mode prefetch window (`VIDEO_PREFETCH_DEPTH` in
/// `state`): those are the only Next-slot files a queued track change can
/// still adopt without a download.
const MAX_PREFETCH_FILES: usize = 5;
/// Byte budget for retained successor prefetches. Long-form uploads (mixes,
/// live sets) are hours of ≤1080p — five of them dwarf a normal queue — so the
/// window is trimmed oldest-first to this budget. The adopted Current file is
/// never counted or evicted: it is what the user is watching.
const MAX_PREFETCH_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Final-quality tier marker (≤1080p ladder or legacy full-ladder bytes).
pub const INDEX_TIER_HIGH: &str = "high";
/// Fast first-pass tier (progressive ≤480p or smaller 360p split fallback)
/// pending its background quality upgrade.
pub const INDEX_TIER_QUICK: &str = "quick";

fn index_entry(value: &serde_json::Value) -> Option<(String, &'static str)> {
    match value {
        // Legacy shape: a bare id string. Every legacy writer recorded
        // full-ladder runs only, so legacy entries are "high".
        serde_json::Value::String(id) => Some((id.clone(), INDEX_TIER_HIGH)),
        serde_json::Value::Object(map) => {
            let id = map.get("id")?.as_str()?.to_string();
            let tier = if map.get("tier").and_then(|t| t.as_str()) == Some(INDEX_TIER_QUICK) {
                INDEX_TIER_QUICK
            } else {
                INDEX_TIER_HIGH
            };
            Some((id, tier))
        }
        _ => None,
    }
}

fn index_value(id: &str, tier: &str) -> serde_json::Value {
    if tier == INDEX_TIER_HIGH {
        serde_json::Value::String(id.to_string())
    } else {
        serde_json::json!({ "id": id, "tier": INDEX_TIER_QUICK })
    }
}

fn index_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(())).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl VideoStage {
    fn index_path(&self) -> PathBuf {
        self.library_root.as_ref()
            .map(|root| root.join(LIBRARY_INDEX_FILE))
            .unwrap_or_else(|| self.root.join(CACHE_INDEX_FILE))
    }
    fn load_index(&self) -> serde_json::Map<String, serde_json::Value> {
        fs::read(self.index_path()).ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default()
    }
    fn save_index(&self, entries: serde_json::Map<String, serde_json::Value>) {
        let path = self.index_path();
        if path.exists() && !valid_index_file(&path) {
            eprintln!("[luno-video] preserving unreadable video index at {}", path.display());
            return;
        }
        if let Ok(bytes) = serde_json::to_vec(&entries) {
            if let Err(error) = write_atomic(&path, &bytes) {
                eprintln!("[luno-video] could not persist video index: {error}");
            }
        }
    }
    /// Indexed YouTube id for a track, if any.
    pub fn indexed_id(&self, track_key: &str) -> Option<String> {
        let _guard = index_lock();
        index_entry(self.load_index().get(track_key)?).map(|(id, _)| id)
    }
    /// Cached MP4 for an indexed track, plus its QUALITY TIER (see the index
    /// docs: "quick" entries still owe their HD upgrade).
    pub fn index_lookup_with_tier(&self, track_key: &str, slot: Slot) -> Option<(String, PathBuf, &'static str)> {
        let _guard = index_lock();
        let (id, tier) = index_entry(self.load_index().get(track_key)?)?;
        let name = match slot { Slot::Current => "current", Slot::Next => "next" };
        let destination = self.root.join(format!("{name}-{id}.mp4"));
        let usable = |path: &Path| path.is_file() && fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false);
        if !usable(&destination) {
            if slot != Slot::Current { return None; }
            let next = self.root.join(format!("next-{id}.mp4"));
            if !usable(&next) || fs::rename(&next, &destination).is_err() { return None; }
        }
        Some((id, destination, tier))
    }
    /// Cached MP4 for an indexed track. For the Current slot a hit in the Next
    /// slot (earlier prefetch of this exact video) is promoted by rename, so
    /// the caller never touches the network for an already-downloaded video.
    pub fn index_lookup(&self, track_key: &str, slot: Slot) -> Option<(String, PathBuf)> {
        self.index_lookup_with_tier(track_key, slot).map(|(id, path, _)| (id, path))
    }
    pub fn record_index(&self, track_key: &str, video_id: &str) {
        self.record_index_tier(track_key, video_id, INDEX_TIER_HIGH);
    }
    /// Record an id with an explicit quality tier ("quick" = its HD upgrade is
    /// still pending; the upgrade pass must flip it back to "high" on success
    /// or every later play re-adopts the quick tier as final).
    pub fn record_index_tier(&self, track_key: &str, video_id: &str, tier: &str) {
        let _guard = index_lock();
        let mut entries = self.load_index();
        entries.insert(track_key.to_string(), index_value(video_id, tier));
        self.save_index(entries);
    }
    /// Flip EVERY entry pointing at `video_id` to the given tier (the HD
    /// upgrade replaced that video's file in place — all keys mapping to it
    /// are now final quality). No-op when nothing maps to the id.
    /// Existing tier recorded for `video_id`, if any key maps to it
    /// (defaults to "high" for unknown ids — matches legacy entries).
    pub fn tier_for_video_id(&self, video_id: &str) -> &'static str {
        let _guard = index_lock();
        self.load_index()
            .values()
            .find_map(|value| index_entry(value).filter(|(id, _)| id == video_id))
            .map(|(_, tier)| tier)
            .unwrap_or(INDEX_TIER_HIGH)
    }
    pub fn set_tier_for_video_id(&self, video_id: &str, tier: &str) {
        let _guard = index_lock();
        let mut entries = self.load_index();
        let mut changed = false;
        for value in entries.values_mut() {
            if let Some((id, current)) = index_entry(value) {
                if id == video_id && current != tier {
                    *value = index_value(&id, tier);
                    changed = true;
                }
            }
        }
        if changed { self.save_index(entries); }
    }
    pub fn index_remove(&self, track_key: &str) {
        let _guard = index_lock();
        let mut entries = self.load_index();
        if entries.remove(track_key).is_some() { self.save_index(entries); }
    }
}

impl VideoStage {
    pub fn at(root: impl Into<PathBuf>, library_root: Option<&Path>) -> Result<Self, StageError> {
        let root = root.into();
        if let Some(library) = library_root {
            if root == library || root.starts_with(library) { return Err(StageError::InvalidRoot); }
        }
        fs::create_dir_all(&root)?;
        if let Some(library) = library_root {
            let portable_index = library.join(LIBRARY_INDEX_FILE);
            let previous_index = root.join(CACHE_INDEX_FILE);
            if !portable_index.exists() && previous_index.is_file() {
                let bytes = fs::read(&previous_index)?;
                if serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .is_some_and(|value| value.is_object())
                {
                    write_atomic(&portable_index, &bytes)?;
                }
            }
        }
        cleanup(&root)?;
        Ok(Self {
            root,
            library_root: library_root.map(Path::to_path_buf),
            generation: 0,
            previous_current: std::sync::Arc::new(std::sync::Mutex::new(None)),
        })
    }
    pub fn root(&self) -> &Path { &self.root }
    /// Destination for an externally-produced MP4 (yt-dlp writes to a PATH,
    /// not a writer handle). Pair with `adopt` once the file exists.
    pub fn external_destination(&self, slot: Slot, key: &str) -> Result<PathBuf, StageError> { self.destination(slot, key) }
    pub fn begin_generation(&mut self) -> u64 { self.generation += 1; self.generation }
    pub fn state(&self, slot: Slot, generation: u64) -> StagedVideo { StagedVideo { slot, generation, state: StageState::NotChecked, path: None } }
    pub fn adopt(&self, slot: Slot, generation: u64, path: impl AsRef<Path>) -> Result<StagedVideo, StageError> {
        self.check_generation(generation)?;
        let path = path.as_ref();
        if !self.contained(path) || !path.is_file() || path.extension().and_then(|x| x.to_str()) != Some("mp4") { return Err(StageError::InvalidPath); }
        Ok(StagedVideo { slot, generation, state: StageState::Ready, path: Some(path.to_path_buf()) })
    }
    pub fn stage<F>(&self, slot: Slot, key: &str, generation: u64, cancel: &AtomicBool, write: F) -> Result<StagedVideo, StageError>
    where F: FnOnce(&mut dyn Write) -> Result<(), String> {
        self.check_generation(generation)?;
        if cancel.load(Ordering::Acquire) { return Err(StageError::Cancelled); }
        let destination = self.destination(slot, key)?;
        if destination.is_file() { return Ok(StagedVideo { slot, generation, state: StageState::Ready, path: Some(destination) }); }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let safe = safe_key(key)?;
        let partial = self.root.join(format!(".{safe}.{stamp}.part"));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&partial)?;
        let result = write(&mut file).map_err(StageError::Io).and_then(|_| {
            file.flush()?;
            if cancel.load(Ordering::Acquire) { return Err(StageError::Cancelled); }
            self.check_generation(generation)?;
            if fs::metadata(&partial)?.len() == 0 { return Err(StageError::Empty); }
            fs::rename(&partial, &destination)?;
            Ok(StagedVideo { slot, generation, state: StageState::Ready, path: Some(destination) })
        });
        if result.is_err() { let _ = fs::remove_file(&partial); }
        result
    }
    pub fn unavailable(&self, slot: Slot, generation: u64) -> StagedVideo { StagedVideo { slot, generation, state: StageState::Unavailable, path: None } }
    pub fn cleanup(&self, preserve: &[PathBuf]) -> Result<(), StageError> {
        let index = self.index_path();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if preserve.contains(&path) || path == index { continue; }
            if path.is_file() { let _ = fs::remove_file(path); }
        }
        Ok(())
    }
    /// Bound the store to the files a live session can still need.
    ///
    /// Called after every Current-slot adoption (a track change made a new MP4
    /// authoritative). Keeps:
    /// - the adopted Current MP4,
    /// - the Current MP4 adopted by the PREVIOUS pass (a superseded staging
    ///   worker may publish a beat late; deleting its file under it would blank
    ///   the stage),
    /// - the newest [`MAX_PREFETCH_FILES`] Next-slot MP4s within
    ///   [`MAX_PREFETCH_BYTES`] — the successor prefetch window,
    /// - the cache index, when it lives in the store.
    ///
    /// Everything else the store wrote goes: earlier `current-*` files, expired
    /// `next-*` prefetches, crashed-download partials, remux temps. [`cleanup`]
    /// still wipes the whole store at startup; this keeps a long-lived session
    /// from accumulating one full video per played track (14 GB observed after
    /// three days of uptime). In-flight `.upgrading-*` temps are preserved —
    /// the HD upgrade runs outside the stager lock — and files the store did
    /// not write are never touched.
    ///
    /// Safe against concurrent writers: staging holds the stager lock across
    /// its download AND adoption, so no `current-*` transfer is in flight here,
    /// and prefetch only writes Next-slot files whose newest member always sits
    /// inside the kept window.
    pub fn evict_after_current(&self, current: &Path) -> Result<(), StageError> {
        self.evict(current, MAX_PREFETCH_FILES, MAX_PREFETCH_BYTES)
    }
    fn evict(&self, current: &Path, max_files: usize, max_bytes: u64) -> Result<(), StageError> {
        let previous = self
            .previous_current
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .replace(current.to_path_buf());
        let index = self.index_path();
        let mut prefetched: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if !path.is_file() || path == index { continue; }
            if path == current || previous.as_deref() == Some(path.as_path()) { continue; }
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            // The HD upgrade downloads to `.upgrading-<file>` OUTSIDE the
            // stager lock (serialized only by heavy-work), so an in-flight
            // merge can exist here. Never unlink its temp: the upgrade renames
            // it over the staged file when it finishes.
            if name.contains(".upgrading-") { continue; }
            let staged_mp4 = (name.starts_with("current-") || name.starts_with("next-")) && name.ends_with(".mp4");
            let write_temp = name.starts_with('.') && (name.ends_with(".part") || name.ends_with(".remuxing.mp4"));
            if name.starts_with("next-") && name.ends_with(".mp4") {
                let metadata = fs::metadata(&path).ok();
                let modified = metadata.as_ref().and_then(|m| m.modified().ok()).unwrap_or(UNIX_EPOCH);
                prefetched.push((path, modified, metadata.map(|m| m.len()).unwrap_or(0)));
            } else if staged_mp4 || write_temp {
                let _ = fs::remove_file(&path);
            }
            // Anything else is not ours (index files, foreign sidecars):
            // leaving it alone keeps this sweep narrow to what the store wrote.
        }
        // Newest first: the window is defined by recency, not by name, so a
        // prefetch for a track that was skipped ages out ahead of live ones.
        prefetched.sort_by(|left, right| right.1.cmp(&left.1));
        let mut kept_bytes = 0u64;
        for (position, (path, _, length)) in prefetched.into_iter().enumerate() {
            // The first (newest) successor is always kept so the queue handoff
            // survives even when one long-form upload exceeds the whole budget.
            let fits = kept_bytes == 0 || kept_bytes.saturating_add(length) <= max_bytes;
            if position < max_files && fits {
                kept_bytes = kept_bytes.saturating_add(length);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(())
    }
    fn check_generation(&self, generation: u64) -> Result<(), StageError> { if generation != self.generation { Err(StageError::StaleGeneration) } else { Ok(()) } }
    fn destination(&self, slot: Slot, key: &str) -> Result<PathBuf, StageError> { let name = match slot { Slot::Current => "current", Slot::Next => "next" }; let safe = safe_key(key)?; Ok(self.root.join(format!("{name}-{safe}.mp4"))) }
    fn contained(&self, path: &Path) -> bool { path.parent() == Some(self.root.as_path()) && self.library_root.as_ref().map(|r| !path.starts_with(r)).unwrap_or(true) }
}

fn valid_index_file(path: &Path) -> bool {
    fs::read(path).ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|value| value.is_object())
}

fn cleanup(root: &Path) -> io::Result<()> {
    // The video store is a SESSION cache, not a library. A fresh app runtime
    // must not resurrect videos from an earlier launch (or silently retain
    // hundreds of MB indefinitely). Within one runtime the VideoStage and its
    // index remain alive, so revisiting a track and queue prefetch handoffs are
    // still instant. Startup removes the MP4s, index, partials, and upgrades.
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_file() { let _ = fs::remove_file(path); }
    }
    Ok(())
}
fn safe_key(key: &str) -> Result<String, StageError> { let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect(); if safe.is_empty() { Err(StageError::InvalidPath) } else { Ok(safe) } }

#[cfg(test)]
mod staging_index_tests {
    use super::*;

    #[test]
    fn index_roundtrips_tiers_and_reads_legacy_strings_as_high() {
        let root = std::env::temp_dir().join(format!("luno-index-tier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let stager = VideoStage::at(&root, None).unwrap();
        // Lookups require a usable staged file on disk.
        for id in ["idHigh", "idQuick", "oldId"] {
            let path = stager.external_destination(Slot::Current, id).unwrap();
            fs::write(&path, b"x").unwrap();
        }
        stager.record_index_tier("k-high", "idHigh", INDEX_TIER_HIGH);
        stager.record_index_tier("k-quick", "idQuick", INDEX_TIER_QUICK);
        // Legacy shape: a bare string written by older builds.
        let mut entries = stager.load_index();
        entries.insert("legacy".to_string(), serde_json::Value::String("oldId".into()));
        stager.save_index(entries);

        assert_eq!(stager.index_lookup_with_tier("k-high", Slot::Current).map(|(_, _, t)| t), Some(INDEX_TIER_HIGH));
        assert_eq!(stager.index_lookup_with_tier("k-quick", Slot::Current).map(|(_, _, t)| t), Some(INDEX_TIER_QUICK));
        assert_eq!(stager.index_lookup_with_tier("legacy", Slot::Current).map(|(id, _, t)| (id == "oldId", t)), Some((true, INDEX_TIER_HIGH)));
        assert_eq!(stager.indexed_id("k-quick").as_deref(), Some("idQuick"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn set_tier_for_video_id_flips_every_matching_key() {
        let root = std::env::temp_dir().join(format!("luno-index-flip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let stager = VideoStage::at(&root, None).unwrap();
        for id in ["shared", "other"] {
            let path = stager.external_destination(Slot::Current, id).unwrap();
            fs::write(&path, b"x").unwrap();
        }
        stager.record_index_tier("a", "shared", INDEX_TIER_QUICK);
        stager.record_index_tier("b", "shared", INDEX_TIER_QUICK);
        stager.record_index_tier("c", "other", INDEX_TIER_QUICK);
        stager.set_tier_for_video_id("shared", INDEX_TIER_HIGH);
        assert_eq!(stager.index_lookup_with_tier("a", Slot::Current).map(|(_, _, t)| t), Some(INDEX_TIER_HIGH));
        assert_eq!(stager.index_lookup_with_tier("b", Slot::Current).map(|(_, _, t)| t), Some(INDEX_TIER_HIGH));
        assert_eq!(stager.index_lookup_with_tier("c", Slot::Current).map(|(_, _, t)| t), Some(INDEX_TIER_QUICK));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod staging_tests {
    use super::*;

    #[test]
    fn a_new_runtime_clears_videos_and_index_from_the_previous_session() {
        let root = std::env::temp_dir().join(format!("luno-session-video-cleanup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let first = VideoStage::at(&root, None).unwrap();
        fs::write(first.external_destination(Slot::Current, "old").unwrap(), b"old video").unwrap();
        first.record_index("artisttitle", "old");
        fs::write(root.join(".old.part"), b"partial").unwrap();

        let second = VideoStage::at(&root, None).unwrap();
        assert!(second.indexed_id("artisttitle").is_none());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod staging_eviction_tests {
    use super::*;

    fn store(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("luno-evict-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    /// Write `bytes` bytes and pin the mtime. Higher `recency` = newer, so the
    /// window ordering does not depend on filesystem timestamp resolution.
    fn write(path: &Path, bytes: usize, recency: u64) {
        fs::write(path, vec![b'x'; bytes]).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + recency))
            .unwrap();
    }

    #[test]
    fn eviction_keeps_the_adopted_current_and_one_predecessor_and_drops_partials() {
        let root = store("current");
        let stager = VideoStage::at(&root, None).unwrap();
        let first = stager.external_destination(Slot::Current, "first").unwrap();
        let second = stager.external_destination(Slot::Current, "second").unwrap();
        let third = stager.external_destination(Slot::Current, "third").unwrap();
        let partial = root.join(".current-first.123.part");
        write(&first, 8, 30);
        write(&partial, 8, 5);

        stager.evict_after_current(&first).unwrap();
        assert!(first.is_file());
        assert!(!partial.is_file(), "stale download partials must go");

        // Track change: the successor becomes current while the previous file
        // is still recent (a late publish may need it).
        write(&second, 8, 20);
        stager.evict_after_current(&second).unwrap();
        assert!(first.is_file() && second.is_file(), "the predecessor survives one pass");

        write(&third, 8, 10);
        write(&root.join("current-abandoned.mp4"), 8, 5);
        stager.evict_after_current(&third).unwrap();
        assert!(!first.is_file(), "the predecessor from two passes ago must go");
        assert!(!root.join("current-abandoned.mp4").is_file(), "unclaimed currents must go");
        assert!(second.is_file() && third.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn eviction_keeps_only_the_newest_prefetch_window() {
        let root = store("window");
        let stager = VideoStage::at(&root, None).unwrap();
        let current = stager.external_destination(Slot::Current, "now").unwrap();
        write(&current, 8, 100);
        let prefetched: Vec<PathBuf> = (0..MAX_PREFETCH_FILES + 3)
            .map(|index| {
                let path = stager.external_destination(Slot::Next, &format!("s{index}")).unwrap();
                write(&path, 8, 60 - index as u64);
                path
            })
            .collect();

        stager.evict_after_current(&current).unwrap();
        for (index, path) in prefetched.iter().enumerate() {
            assert_eq!(path.is_file(), index < MAX_PREFETCH_FILES, "successor {index}");
        }
        assert!(current.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn eviction_trims_prefetches_to_the_byte_budget_oldest_first() {
        let root = store("bytes");
        let stager = VideoStage::at(&root, None).unwrap();
        let current = stager.external_destination(Slot::Current, "now").unwrap();
        write(&current, 8, 100);
        let newest = stager.external_destination(Slot::Next, "newest").unwrap();
        let older = stager.external_destination(Slot::Next, "older").unwrap();
        write(&newest, 10, 20);
        write(&older, 10, 10);

        stager.evict(&current, MAX_PREFETCH_FILES, 15).unwrap();
        assert!(newest.is_file(), "the immediate successor fits the budget");
        assert!(!older.is_file(), "the older prefetch is over budget");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn eviction_never_drops_the_only_successor_even_past_the_byte_budget() {
        let root = store("oversize");
        let stager = VideoStage::at(&root, None).unwrap();
        let current = stager.external_destination(Slot::Current, "now").unwrap();
        let successor = stager.external_destination(Slot::Next, "huge").unwrap();
        write(&current, 8, 100);
        write(&successor, 100, 10);

        stager.evict(&current, MAX_PREFETCH_FILES, 10).unwrap();
        assert!(successor.is_file(), "the queue handoff must keep a file to promote");
        assert!(current.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn eviction_preserves_an_in_flight_upgrade_temp() {
        let root = store("upgrade");
        let stager = VideoStage::at(&root, None).unwrap();
        let current = stager.external_destination(Slot::Current, "now").unwrap();
        let upgrading = root.join(".upgrading-current-now.mp4");
        write(&current, 8, 10);
        write(&upgrading, 8, 20);

        stager.evict_after_current(&current).unwrap();
        assert!(upgrading.is_file(), "the upgrade renames this file over the staged one");
        assert!(current.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn eviction_preserves_an_index_stored_beside_the_videos() {
        let root = store("index");
        let stager = VideoStage::at(&root, None).unwrap();
        stager.record_index("artisttitle", "abc");
        let current = stager.external_destination(Slot::Current, "now").unwrap();
        let stale = root.join("current-stale.mp4");
        write(&current, 8, 5);
        write(&stale, 8, 9);

        stager.evict_after_current(&current).unwrap();
        assert_eq!(stager.indexed_id("artisttitle").as_deref(), Some("abc"));
        assert!(root.join(CACHE_INDEX_FILE).is_file());
        assert!(!stale.is_file());
        let _ = fs::remove_dir_all(&root);
    }
}
