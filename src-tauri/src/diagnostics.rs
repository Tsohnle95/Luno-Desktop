//! Bounded slow-path diagnostics written beside the app's logs.
//!
//! Only anomalies are recorded (a slow transport command, load phase, event
//! delivery, or audio start), so the file stays small and can be read after a
//! user reproduces a problem. Nothing here runs on the UI thread and a write
//! failure is never fatal.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const MAX_BYTES: u64 = 1_048_576;

static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Install the diagnostics file location. Called once during app setup.
pub fn configure(path: PathBuf) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    *PATH.lock().unwrap_or_else(|error| error.into_inner()) = Some(path);
}

pub fn is_configured() -> bool {
    PATH.lock().unwrap_or_else(|error| error.into_inner()).is_some()
}

/// Append one timestamped line. Never panics and ignores I/O failures.
pub fn record(message: &str) {
    let path = PATH.lock().unwrap_or_else(|error| error.into_inner()).clone();
    let Some(path) = path else { return };
    rotate_if_needed(&path);
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{stamp}] {message}");
    }
}

fn rotate_if_needed(path: &Path) {
    let too_big = std::fs::metadata(path).map(|metadata| metadata.len() > MAX_BYTES).unwrap_or(false);
    if !too_big {
        return;
    }
    let previous = PathBuf::from(format!("{}.1", path.display()));
    let _ = std::fs::rename(path, previous);
}
