//! Process-tree setup and termination shared by managed media helpers.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

pub const DEFAULT_KILL_GRACE: Duration = Duration::from_millis(250);

/// Root for per-child temporary trees. Production points this at the app
/// cache so leftovers are ours to find and remove; unset callers (tests,
/// embedders) get an identifiable process-owned directory under the system
/// temp root.
static CHILD_TEMP_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static CHILD_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Install the process-wide child temp root. First call wins; production calls
/// this once during setup before any helper can run.
pub fn set_child_temp_root(root: PathBuf) {
    let _ = CHILD_TEMP_ROOT.set(root);
}

pub fn child_temp_root() -> PathBuf {
    CHILD_TEMP_ROOT.get().cloned().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("luno-child-tmp-{}", std::process::id()))
    })
}

/// A private temporary directory owned by one spawned helper. Dropping it
/// removes the whole tree, including a PyInstaller one-file extraction that
/// the child could not clean up after SIGTERM/SIGKILL (the historical 65 MB
/// leak per killed yt-dlp).
pub struct IsolatedTemp {
    path: PathBuf,
}

impl IsolatedTemp {
    pub fn create(root: &Path, label: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(root)?;
        let seq = CHILD_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = root.join(format!("luno-child-{label}-{}-{seq}-{stamp}", std::process::id()));
        std::fs::create_dir(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path { &self.path }
}

impl Drop for IsolatedTemp {
    fn drop(&mut self) {
        // macOS permits unlinking files that a not-yet-reaped descendant still
        // holds, so cleanup is safe immediately after termination. Failures are
        // non-fatal; the startup sweep retries stale trees.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Give `command` a private TMPDIR/TMP/TEMP. Returns `None` when the directory
/// cannot be created: spawning still proceeds (the child is not the problem),
/// but the caller should treat temp containment as unavailable.
pub fn isolate_child_temp(command: &mut Command, label: &str) -> Option<IsolatedTemp> {
    let root = child_temp_root();
    let temp = IsolatedTemp::create(&root, label).ok()?;
    command
        .env("TMPDIR", temp.path())
        .env("TMP", temp.path())
        .env("TEMP", temp.path());
    Some(temp)
}

/// Remove process-owned child temp trees older than `max_age`. Called at app
/// startup so a crash mid-transfer cannot accumulate extraction trees.
pub fn sweep_stale_child_temp(max_age: Duration) -> usize {
    sweep_stale_child_temp_in(&child_temp_root(), max_age)
}

/// Sweep implementation with an explicit root (testable without touching the
/// process-wide root that concurrent tests are using).
pub fn sweep_stale_child_temp_in(root: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("luno-child-") { continue; }
        let Ok(metadata) = entry.metadata() else { continue; };
        let age = metadata.modified().ok().and_then(|modified| SystemTime::now().duration_since(modified).ok()).unwrap_or_default();
        if age < max_age { continue; }
        if std::fs::remove_dir_all(entry.path()).is_ok() { removed += 1; }
    }
    removed
}

/// Put a helper and its subprocesses in a private group so cancellation reaches
/// yt-dlp/ffmpeg descendants as well as the shell wrapper.
pub fn isolate_process_group(command: &mut Command) {
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Stop the complete process group, reap the direct child, and escalate if a
/// descendant ignores TERM. The group is checked after reaping the direct
/// child because the wrapper can exit before one of its own children does.
pub fn terminate_process_tree(child: &mut Child, grace: Duration) {
    #[cfg(unix)]
    {
        let group = -(child.id() as i32);
        unsafe {
            let _ = libc::kill(group, libc::SIGTERM);
        }
        let deadline = Instant::now() + grace;
        loop {
            let group_exists = unsafe { libc::kill(group, 0) == 0 };
            if !group_exists || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // Keep the direct child unreaped until all signals are sent: once its
        // PID is reaped, the OS can reuse that number for an unrelated group.
        if unsafe { libc::kill(group, 0) == 0 } {
            unsafe {
                let _ = libc::kill(group, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = grace;
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod temp_isolation_tests {
    use super::*;
    use crate::process::supervisor::{ProcessRegistry, ProcessSpec, Supervisor, SuperviseError};
    use crate::runtime::task_registry::CancellationToken;
    use std::os::unix::fs::PermissionsExt;

    fn script(label: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("luno-temp-test-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("probe.sh");
        std::fs::write(&path, format!("#!/bin/sh\nprintf '%s' \"$TMPDIR\" > \"$0.tmpdir\"\nprintf probe > \"$TMPDIR/probe.txt\"\n{body}\n")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn reported_temp(path: &Path) -> PathBuf {
        PathBuf::from(std::fs::read_to_string(path.with_extension("sh.tmpdir")).expect("child reported TMPDIR"))
    }

    #[test]
    fn isolated_temp_is_removed_after_a_normal_exit() {
        let path = script("exit", "exit 0");
        let supervisor = Supervisor::new(ProcessRegistry::new());
        supervisor.run(ProcessSpec::new(&path, Vec::new(), Duration::from_secs(5))).unwrap();
        let temp = reported_temp(&path);
        assert!(temp.starts_with(child_temp_root()), "{temp:?} must live under the child temp root");
        assert!(!temp.exists(), "helper temp tree must be removed after exit");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn isolated_temp_is_removed_after_a_timeout() {
        let path = script("timeout", "sleep 5");
        let supervisor = Supervisor::new(ProcessRegistry::new());
        let result = supervisor.run(ProcessSpec::new(&path, Vec::new(), Duration::from_millis(150)));
        assert!(matches!(result, Err(SuperviseError::Timeout)), "expected timeout, got {result:?}");
        let temp = reported_temp(&path);
        assert!(!temp.exists(), "helper temp tree must be removed after a timeout");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn isolated_temp_is_removed_after_cancellation() {
        let path = script("cancel", "sleep 5");
        let supervisor = Supervisor::new(ProcessRegistry::new());
        let token = CancellationToken::new();
        let cancel = token.clone();
        std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(150)); cancel.cancel(); });
        let result = supervisor.run_cancellable(ProcessSpec::new(&path, Vec::new(), Duration::from_secs(10)), &token);
        assert!(matches!(result, Err(SuperviseError::Cancelled)), "expected cancellation, got {result:?}");
        let temp = reported_temp(&path);
        // Cleanup after cancellation can race the supervisor thread; poll briefly.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while temp.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!temp.exists(), "helper temp tree must be removed after cancellation");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn sweep_removes_only_trees_older_than_the_threshold() {
        let root = std::env::temp_dir().join(format!("luno-sweep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("luno-child-old-a")).unwrap();
        std::fs::create_dir_all(root.join("luno-child-old-b")).unwrap();
        assert_eq!(sweep_stale_child_temp_in(&root, Duration::ZERO), 2);
        std::fs::create_dir_all(root.join("luno-child-fresh")).unwrap();
        assert_eq!(sweep_stale_child_temp_in(&root, Duration::from_secs(3600)), 0);
        assert!(root.join("luno-child-fresh").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
