//! Client for the persistent `luno-ytdlp-worker`.
//!
//! One long-lived yt-dlp process per app session. The bundled one-file yt-dlp
//! spends ~4.5 s unpacking and re-validating its Python runtime on every
//! launch; the worker pays that once and answers jobs in ~0.1-1 s afterwards.
//!
//! The worker is optional: when the artifact is absent, unverifiable, or dies,
//! callers fall back to the CLI path. It is never downloaded at runtime.

use crate::process::child::{isolate_child_temp, IsolatedTemp};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const WORKER_DIR: &str = "luno-ytdlp-worker";
pub const WORKER_BIN: &str = "luno-ytdlp-worker";
/// First `ready` line must arrive within this window (cold onedir start is
/// well under a second; a larger window tolerates a busy machine).
const READY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerCandidate {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerPlanStream {
    pub format_id: String,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerProgress {
    pub video_id: Option<String>,
    pub format_id: Option<String>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobUpdate {
    Plan(Vec<WorkerPlanStream>),
    Progress(WorkerProgress),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorkerEvent {
    Update(JobUpdate),
    Done { results: Vec<WorkerCandidate>, path: Option<PathBuf> },
    Error(String),
    Cancelled,
}

pub struct YtdlpWorker {
    version: String,
    next_id: AtomicU64,
    jobs: Arc<Mutex<HashMap<u64, Sender<WorkerEvent>>>>,
    send_line: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>,
    alive: Arc<AtomicBool>,
    child: Mutex<Option<Child>>,
    _temp: Option<IsolatedTemp>,
}

impl std::fmt::Debug for YtdlpWorker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("YtdlpWorker")
            .field("version", &self.version)
            .field("alive", &self.is_alive())
            .finish_non_exhaustive()
    }
}

impl YtdlpWorker {
    /// Locate the provisioned worker beside the managed binaries.
    pub fn discover(managed_dir: Option<&Path>) -> Option<PathBuf> {
        let dir = managed_dir?;
        let candidate = dir.join(WORKER_DIR).join(WORKER_BIN);
        let metadata = std::fs::metadata(&candidate).ok()?;
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
        }
        Some(candidate)
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn spawn(path: &Path) -> Result<Self, String> {
        let mut command = Command::new(path);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let temp = isolate_child_temp(&mut command, "ytdlp-worker");
        let mut child = command.spawn().map_err(|error| format!("worker could not start: {error}"))?;
        let stdin = child.stdin.take().ok_or_else(|| "worker stdin unavailable".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "worker stdout unavailable".to_string())?;
        let stderr = child.stderr.take();
        let jobs: Arc<Mutex<HashMap<u64, Sender<WorkerEvent>>>> = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let (ready_tx, ready_rx) = channel::<String>();
        {
            let jobs = jobs.clone();
            let alive = alive.clone();
            std::thread::Builder::new()
                .name("luno-ytdlp-worker-events".into())
                .spawn(move || {
                    let mut ready = Some(ready_tx);
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else { continue };
                        if value.get("op").and_then(Value::as_str) == Some("ready") {
                            if let Some(sender) = ready.take() {
                                let version = value.get("version").and_then(Value::as_str).unwrap_or("unknown").to_string();
                                let _ = sender.send(version);
                            }
                            continue;
                        }
                        let Some(id) = value.get("id").and_then(Value::as_u64) else { continue };
                        let Some(event) = parse_event(&value) else { continue };
                        if let Some(sender) = jobs.lock().unwrap_or_else(|error| error.into_inner()).get(&id) {
                            let _ = sender.send(event);
                        }
                    }
                    alive.store(false, Ordering::Release);
                    // Dropping every sender disconnects waiters so callers fail
                    // fast instead of waiting out their full timeout.
                    jobs.lock().unwrap_or_else(|error| error.into_inner()).clear();
                })
                .map_err(|error| format!("worker event reader failed: {error}"))?;
        }
        if let Some(stderr) = stderr {
            std::thread::Builder::new()
                .name("luno-ytdlp-worker-log".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        if !line.trim().is_empty() {
                            eprintln!("[luno-ytdlp-worker] {line}");
                        }
                    }
                })
                .ok();
        }
        let version = match ready_rx.recv_timeout(READY_TIMEOUT) {
            Ok(version) => version,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("worker did not become ready".into());
            }
        };
        let stdin: Arc<Mutex<Option<ChildStdin>>> = Arc::new(Mutex::new(Some(stdin)));
        let send_line = {
            let stdin = Arc::clone(&stdin);
            Arc::new(move |line: &str| -> Result<(), String> {
                let mut guard = stdin.lock().unwrap_or_else(|error| error.into_inner());
                let Some(stdin) = guard.as_mut() else { return Err("worker stdin closed".into()) };
                writeln!(stdin, "{line}")
                    .and_then(|_| stdin.flush())
                    .map_err(|error| error.to_string())
            })
        };
        Ok(Self { version, next_id: AtomicU64::new(1), jobs, send_line, alive, child: Mutex::new(Some(child)), _temp: temp })
    }

    #[cfg(test)]
    fn from_transport(
        version: &str,
        jobs: Arc<Mutex<HashMap<u64, Sender<WorkerEvent>>>>,
        send_line: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>,
        alive: Arc<AtomicBool>,
    ) -> Self {
        Self { version: version.into(), next_id: AtomicU64::new(1), jobs, send_line, alive, child: Mutex::new(None), _temp: None }
    }

    pub fn search(&self, query: &str, limit: usize, cancel: &AtomicBool, timeout: Duration) -> Result<Vec<WorkerCandidate>, String> {
        let request = json!({ "op": "search", "query": query, "limit": limit });
        match self.run_job(request, cancel, timeout, &|_| {})? {
            WorkerEvent::Done { results, .. } => Ok(results),
            WorkerEvent::Error(message) => Err(message),
            WorkerEvent::Cancelled => Err("cancelled".into()),
            WorkerEvent::Update(_) => Err("worker returned an unexpected update".into()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn download(
        &self,
        url: &str,
        destination: &Path,
        ladder: &str,
        ffmpeg_dir: Option<&Path>,
        report_progress: bool,
        cancel: &AtomicBool,
        timeout: Duration,
        on_update: &(dyn Fn(JobUpdate) + Send + Sync),
    ) -> Result<(), String> {
        let request = json!({
            "op": "download",
            "url": url,
            "destination": destination.display().to_string(),
            "ladder": ladder,
            "ffmpeg_dir": ffmpeg_dir.map(|dir| dir.display().to_string()),
            "progress": report_progress,
        });
        match self.run_job(request, cancel, timeout, on_update)? {
            WorkerEvent::Done { .. } => Ok(()),
            WorkerEvent::Error(message) => Err(message),
            WorkerEvent::Cancelled => Err("cancelled".into()),
            WorkerEvent::Update(_) => Err("worker returned an unexpected update".into()),
        }
    }

    fn run_job(
        &self,
        mut request: Value,
        cancel: &AtomicBool,
        timeout: Duration,
        on_update: &(dyn Fn(JobUpdate) + Send + Sync),
    ) -> Result<WorkerEvent, String> {
        if !self.is_alive() {
            return Err("worker is not running".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = channel();
        self.jobs.lock().unwrap_or_else(|error| error.into_inner()).insert(id, sender);
        request["id"] = json!(id);
        if let Err(error) = (self.send_line)(&request.to_string()) {
            self.jobs.lock().unwrap_or_else(|error| error.into_inner()).remove(&id);
            self.alive.store(false, Ordering::Release);
            return Err(format!("worker request failed: {error}"));
        }
        let deadline = Instant::now() + timeout;
        let mut cancel_sent = false;
        loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(WorkerEvent::Update(update)) => on_update(update),
                Ok(terminal) => {
                    self.jobs.lock().unwrap_or_else(|error| error.into_inner()).remove(&id);
                    return Ok(terminal);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.jobs.lock().unwrap_or_else(|error| error.into_inner()).remove(&id);
                    return Err("worker stopped".into());
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !cancel_sent && cancel.load(Ordering::Acquire) {
                cancel_sent = true;
                let _ = (self.send_line)(&json!({ "id": id, "op": "cancel" }).to_string());
            }
            if Instant::now() >= deadline {
                self.jobs.lock().unwrap_or_else(|error| error.into_inner()).remove(&id);
                let _ = (self.send_line)(&json!({ "id": id, "op": "cancel" }).to_string());
                return Err("worker job timed out".into());
            }
        }
    }

    pub fn shutdown(&self) {
        let _ = (self.send_line)("{\"op\":\"shutdown\"}");
        if let Some(mut child) = self.child.lock().unwrap_or_else(|error| error.into_inner()).take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        self.alive.store(false, Ordering::Release);
    }
}

impl Drop for YtdlpWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn parse_event(value: &Value) -> Option<WorkerEvent> {
    match value.get("event")?.as_str()? {
        "plan" => {
            let streams = value
                .get("streams")?
                .as_array()?
                .iter()
                .filter_map(|stream| {
                    let format_id = stream.get("format_id")?.as_str()?.to_string();
                    if format_id.is_empty() {
                        return None;
                    }
                    Some(WorkerPlanStream { format_id, total_bytes: stream.get("total").and_then(Value::as_u64) })
                })
                .collect();
            Some(WorkerEvent::Update(JobUpdate::Plan(streams)))
        }
        "progress" => Some(WorkerEvent::Update(JobUpdate::Progress(WorkerProgress {
            video_id: optional_string(value, "video_id"),
            format_id: optional_string(value, "format_id"),
            vcodec: optional_string(value, "vcodec"),
            acodec: optional_string(value, "acodec"),
            downloaded_bytes: value.get("downloaded").and_then(Value::as_u64).unwrap_or(0),
            total_bytes: value.get("total").and_then(Value::as_u64),
        }))),
        "done" => {
            let results = value
                .get("results")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            Some(WorkerCandidate {
                                id: item.get("id")?.as_str()?.to_string(),
                                title: item.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                                artist: optional_string(item, "artist"),
                                url: item.get("url")?.as_str()?.to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let path = value.get("path").and_then(Value::as_str).map(PathBuf::from);
            Some(WorkerEvent::Done { results, path })
        }
        "error" => Some(WorkerEvent::Error(
            value.get("message").and_then(Value::as_str).unwrap_or("worker job failed").to_string(),
        )),
        "cancelled" => Some(WorkerEvent::Cancelled),
        _ => None,
    }
}

fn optional_string(value: &Value, key: &str) -> Option<String> {
    let text = value.get(key).and_then(Value::as_str)?.trim();
    if text.is_empty() || matches!(text, "NA" | "None" | "none" | "null" | "N/A" | "-") {
        return None;
    }
    Some(text.to_string())
}

// -- process-wide handle --------------------------------------------------------

static WORKER: Mutex<Option<Arc<YtdlpWorker>>> = Mutex::new(None);
static WORKER_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Configure the provisioned worker path (once, during app setup). Passing a
/// new path stops any existing worker so the next call restarts from it.
pub fn configure(path: Option<PathBuf>) {
    let mut configured = WORKER_PATH.lock().unwrap_or_else(|error| error.into_inner());
    if *configured == path {
        return;
    }
    *configured = path;
    drop(configured);
    shutdown();
}

/// The worker for this session, started lazily. `None` means the artifact is
/// absent or failed to start; callers must use the CLI fallback.
pub fn current() -> Option<Arc<YtdlpWorker>> {
    let mut handle = WORKER.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(worker) = handle.as_ref() {
        if worker.is_alive() {
            return Some(worker.clone());
        }
    }
    *handle = None;
    let path = WORKER_PATH.lock().unwrap_or_else(|error| error.into_inner()).clone()?;
    match YtdlpWorker::spawn(&path) {
        Ok(worker) => {
            let worker = Arc::new(worker);
            eprintln!("[luno-ytdlp-worker] started (yt-dlp {})", worker.version());
            *handle = Some(worker.clone());
            Some(worker)
        }
        Err(error) => {
            eprintln!("[luno-ytdlp-worker] unavailable: {error}");
            None
        }
    }
}

/// Stop and forget the current worker (shutdown, or a failed/older binary).
pub fn shutdown() {
    let worker = WORKER.lock().unwrap_or_else(|error| error.into_inner()).take();
    if let Some(worker) = worker {
        worker.shutdown();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    type Registry = Arc<Mutex<HashMap<u64, Sender<WorkerEvent>>>>;

    /// A transport double: requests are parsed and answered in-process so the
    /// client's job/cancel/timeout logic is deterministic and needs no child.
    fn harness(answer: impl Fn(Value, &Registry) + Send + Sync + 'static) -> (YtdlpWorker, Arc<AtomicBool>) {
        let jobs: Registry = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let send_jobs = jobs.clone();
        let answer = Arc::new(answer);
        let send_line: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync> = Arc::new(move |line: &str| {
            let value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
            let jobs = send_jobs.clone();
            let answer = Arc::clone(&answer);
            std::thread::spawn(move || {
                // Give run_job a moment to install its receiver.
                std::thread::sleep(Duration::from_millis(10));
                answer(value, &jobs);
            });
            Ok(())
        });
        let worker = YtdlpWorker::from_transport("2026.08.19", jobs, send_line, alive.clone());
        (worker, alive)
    }

    fn send(jobs: &Registry, id: u64, event: WorkerEvent) {
        if let Some(sender) = jobs.lock().unwrap_or_else(|error| error.into_inner()).get(&id) {
            let _ = sender.send(event);
        }
    }

    #[test]
    fn search_maps_candidates() {
        let (worker, _) = harness(|request, jobs| {
            let id = request.get("id").unwrap().as_u64().unwrap();
            send(jobs, id, WorkerEvent::Done {
                results: vec![WorkerCandidate { id: "abc".into(), title: "Song".into(), artist: Some("Artist".into()), url: "https://youtu.be/abc".into() }],
                path: None,
            });
        });
        let cancel = AtomicBool::new(false);
        let results = worker.search("Artist Song", 8, &cancel, Duration::from_secs(2)).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "abc");
        assert_eq!(results[0].artist.as_deref(), Some("Artist"));
    }

    #[test]
    fn download_forwards_plan_and_progress_updates() {
        let (worker, _) = harness(|request, jobs| {
            let id = request.get("id").unwrap().as_u64().unwrap();
            send(jobs, id, WorkerEvent::Update(JobUpdate::Plan(vec![WorkerPlanStream { format_id: "137".into(), total_bytes: Some(900) }])));
            send(jobs, id, WorkerEvent::Update(JobUpdate::Progress(WorkerProgress {
                video_id: Some("vid".into()), format_id: Some("137".into()), vcodec: Some("avc1".into()), acodec: None,
                downloaded_bytes: 450, total_bytes: Some(900),
            })));
            send(jobs, id, WorkerEvent::Done { results: vec![], path: Some(PathBuf::from("/tmp/out.mp4")) });
        });
        let updates = Arc::new(Mutex::new(Vec::new()));
        let sink = updates.clone();
        let cancel = AtomicBool::new(false);
        worker
            .download("https://youtu.be/vid", Path::new("/tmp/out.mp4"), "bv*+ba/b", None, true, &cancel, Duration::from_secs(2), &move |update| {
                sink.lock().unwrap_or_else(|error| error.into_inner()).push(update);
            })
            .unwrap();
        let updates = updates.lock().unwrap_or_else(|error| error.into_inner()).clone();
        assert_eq!(updates.len(), 2);
        assert!(matches!(&updates[0], JobUpdate::Plan(streams) if streams[0].format_id == "137"));
        assert!(matches!(&updates[1], JobUpdate::Progress(progress) if progress.downloaded_bytes == 450));
    }

    #[test]
    fn cancellation_sends_a_cancel_request_and_reports_it() {
        let cancels = Arc::new(Mutex::new(Vec::new()));
        let cancel_log = cancels.clone();
        let jobs: Registry = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let send_jobs = jobs.clone();
        let send_line: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync> = Arc::new(move |line: &str| {
            let value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
            if value.get("op").and_then(Value::as_str) == Some("cancel") {
                let id = value.get("id").unwrap().as_u64().unwrap();
                cancel_log.lock().unwrap_or_else(|error| error.into_inner()).push(id);
                send(&send_jobs, id, WorkerEvent::Cancelled);
            }
            Ok(())
        });
        let worker = YtdlpWorker::from_transport("2026.08.19", jobs, send_line, alive);
        let cancel = Arc::new(AtomicBool::new(false));
        let canceller = cancel.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(80)); canceller.store(true, Ordering::Release); });
        let error = worker.download("https://youtu.be/vid", Path::new("/tmp/out.mp4"), "b", None, false, &cancel, Duration::from_secs(2), &|_| {}).unwrap_err();
        assert_eq!(error, "cancelled");
        assert_eq!(cancels.lock().unwrap_or_else(|error| error.into_inner()).len(), 1);
    }

    #[test]
    fn a_dead_worker_fails_fast_instead_of_hanging() {
        let jobs: Registry = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(false));
        let worker = YtdlpWorker::from_transport("2026.08.19", jobs, Arc::new(|_| Ok(())), alive);
        let cancel = AtomicBool::new(false);
        let error = worker.search("anything", 1, &cancel, Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("not running"), "{error}");
    }

    #[test]
    fn slow_jobs_time_out_and_send_a_cancel() {
        let cancels = Arc::new(Mutex::new(0usize));
        let cancel_count = cancels.clone();
        let jobs: Registry = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let send_line: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync> = Arc::new(move |line: &str| {
            let value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
            if value.get("op").and_then(Value::as_str) == Some("cancel") {
                *cancel_count.lock().unwrap_or_else(|error| error.into_inner()) += 1;
            }
            Ok(())
        });
        let worker = YtdlpWorker::from_transport("2026.08.19", jobs, send_line, alive);
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let error = worker.search("anything", 1, &cancel, Duration::from_millis(200)).unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(*cancels.lock().unwrap_or_else(|error| error.into_inner()), 1);
    }

    /// Manual round trip against the provisioned artifact (network). Run:
    ///   LUNO_YTDLP_WORKER=... cargo test --lib provisioned_worker_round_trip -- --ignored --nocapture
    /// or provision `src-tauri/resources/bin/luno-ytdlp-worker/`.
    #[test]
    #[ignore = "requires the provisioned worker artifact and network access"]
    fn provisioned_worker_round_trip() {
        let path = std::env::var_os("LUNO_YTDLP_WORKER")
            .map(PathBuf::from)
            .or_else(|| YtdlpWorker::discover(Some(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/bin"))))
            .expect("worker artifact is not provisioned");
        let worker = YtdlpWorker::spawn(&path).expect("worker should start");
        let cancel = AtomicBool::new(false);
        let results = worker.search("Abstract Exposed", 3, &cancel, Duration::from_secs(45)).expect("search");
        assert!(!results.is_empty());
        let destination = std::env::temp_dir().join(format!("luno-worker-roundtrip-{}.mp4", std::process::id()));
        let updates = Arc::new(Mutex::new(0usize));
        let sink = updates.clone();
        worker
            .download(
                &results[0].url,
                &destination,
                "b[ext=mp4][vcodec^=avc1][height<=360]",
                None,
                true,
                &cancel,
                Duration::from_secs(180),
                &move |update| {
                    if matches!(update, JobUpdate::Progress(_)) {
                        *sink.lock().unwrap_or_else(|error| error.into_inner()) += 1;
                    }
                },
            )
            .expect("download");
        assert!(destination.is_file());
        assert!(*updates.lock().unwrap_or_else(|error| error.into_inner()) > 0);
        let _ = std::fs::remove_file(&destination);
    }

    #[test]
    fn discover_requires_an_executable_entry() {
        let root = std::env::temp_dir().join(format!("luno-worker-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(WORKER_DIR)).unwrap();
        assert!(YtdlpWorker::discover(Some(&root)).is_none(), "missing binary must not resolve");
        let entry = root.join(WORKER_DIR).join(WORKER_BIN);
        std::fs::write(&entry, b"#!/bin/sh\n").unwrap();
        assert!(YtdlpWorker::discover(Some(&root)).is_none(), "non-executable must not resolve");
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&entry).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&entry, permissions).unwrap();
        assert_eq!(YtdlpWorker::discover(Some(&root)), Some(entry));
        let _ = std::fs::remove_dir_all(&root);
    }
}
