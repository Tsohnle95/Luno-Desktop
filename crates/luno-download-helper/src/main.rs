//! Native replacement for the POSIX shell download helper.
//!
//! The shell script is fine on macOS/Linux but Windows cannot guarantee `sh`,
//! so the same contract lives here: build the yt-dlp argument vector, keep the
//! download inside a per-job staging directory next to the destination, then
//! move the single produced file into place atomically-ish. The engine parses
//! the child's `LUNO_PROGRESS=` / `LUNO_BYTES=` lines from stdout, so the child
//! inherits stdout/stderr untouched.
//!
//! Contract (mirrors `src-tauri/resources/bin/luno-download-helper`):
//!   luno-download-helper <target> [<source>]   (or LUNO_DOWNLOAD_SOURCE)
//!   env: LUNO_PREVIEW=1, LUNO_DOWNLOAD_FORMAT, LUNO_DOWNLOAD_SOURCE
//!   exit: 2 missing arguments, 1 helper/setup/output failure, else yt-dlp's

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

const PROGRESS_TEMPLATE: &str = "download:LUNO_PROGRESS=%(progress._percent_str)s";
const PREVIEW_PROGRESS_TEMPLATE: &str = "download:LUNO_BYTES=%(progress.downloaded_bytes)s;LUNO_TOTAL=%(progress.total_bytes)s;LUNO_ESTIMATE=%(progress.total_bytes_estimate)s;LUNO_STATUS=%(progress.status)s";
const EXTRACT_POSTPROCESSOR: &str = "ExtractAudio+ffmpeg_o:-c:a aac -ar 44100 -ac 2 -af loudnorm=I=-14:LRA=11:TP=-1.5";

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let target = args.first().filter(|value| !value.is_empty()).cloned();
    let source = args
        .get(1)
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| std::env::var_os("LUNO_DOWNLOAD_SOURCE").filter(|value| !value.is_empty()));

    let Some(target) = target else {
        eprintln!("download helper: missing output path");
        exit(2);
    };
    let Some(source) = source else {
        eprintln!("download helper: no download source (URL or search query) was provided");
        exit(2);
    };
    let target = PathBuf::from(target);
    let preview = std::env::var("LUNO_PREVIEW").map(|value| value == "1").unwrap_or(false);

    let here = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let downloader = if is_executable(&here.join("yt-dlp")) {
        here.join("yt-dlp")
    } else if command_on_path("yt-dlp").is_some() {
        PathBuf::from("yt-dlp")
    } else {
        eprintln!("download helper: yt-dlp is not available");
        exit(1);
    };

    let mut command_args: Vec<OsString> = vec![
        "--ignore-config".into(),
        "--no-playlist".into(),
        "--newline".into(),
        "--progress-delta".into(),
        "0.25".into(),
    ];
    if let Some(node) = command_on_path("node") {
        command_args.push("--js-runtimes".into());
        command_args.push(format!("node:{}", node.display()).into());
    }
    if preview {
        command_args.push("--progress-template".into());
        command_args.push(PREVIEW_PROGRESS_TEMPLATE.into());
    } else {
        command_args.push("--progress-template".into());
        command_args.push(PROGRESS_TEMPLATE.into());
    }
    let format = std::env::var("LUNO_DOWNLOAD_FORMAT").unwrap_or_else(|_| "bestaudio/best".into());
    command_args.push("-f".into());
    command_args.push(format.into());
    if !preview {
        for flag in ["-x", "--audio-format", "m4a", "--audio-quality", "0", "--embed-thumbnail", "--embed-metadata", "--convert-thumbnails", "jpg", "--ppa"] {
            command_args.push(flag.into());
        }
        command_args.push(EXTRACT_POSTPROCESSOR.into());
    }
    if is_executable(&here.join("ffmpeg")) {
        command_args.push("--ffmpeg-location".into());
        command_args.push(here.clone().into_os_string());
    }

    let target_dir = target.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let target_name = target
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| OsString::from("download.m4a"));
    let staging_root = target_dir.join(".luno-download-staging");
    if is_symlink(&staging_root) {
        eprintln!("download helper: staging path must not be a symlink");
        exit(1);
    }
    if !staging_root.is_dir() {
        if std::fs::create_dir(&staging_root).is_err() && !staging_root.is_dir() {
            eprintln!("download helper: staging directory is unavailable");
            exit(1);
        }
        if is_symlink(&staging_root) {
            eprintln!("download helper: staging path must not be a symlink");
            exit(1);
        }
    }
    let staging = staging_root.join(format!("{}.{}", target_name.to_string_lossy(), std::process::id()));
    if std::fs::create_dir(&staging).is_err() {
        eprintln!("download helper: per-download staging directory is unavailable");
        exit(1);
    }
    let staging_guard = StagingGuard { root: staging_root, dir: staging.clone() };
    let part = staging.join(format!("{}.part", target_name.to_string_lossy()));
    for entry in std::fs::read_dir(&staging).into_iter().flatten().flatten() {
        let _ = std::fs::remove_file(entry.path());
    }

    command_args.push("-o".into());
    command_args.push(format!("{}.%(ext)s", part.display()).into());
    command_args.push("--".into());
    command_args.push(source);

    let status = Command::new(&downloader).args(&command_args).status();
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            eprintln!("download helper: could not start yt-dlp: {error}");
            drop(staging_guard);
            exit(1);
        }
    };
    if !status.success() {
        drop(staging_guard);
        exit(status.code().unwrap_or(1));
    }

    let produced = single_output(&part);
    let Some(produced) = produced else {
        eprintln!("download helper: download produced no output file");
        drop(staging_guard);
        exit(1);
    };
    if let Err(error) = std::fs::rename(&produced, &target) {
        eprintln!("download helper: could not move the download into place: {error}");
        drop(staging_guard);
        exit(1);
    }
    drop(staging_guard);
}

/// The single produced file: the helper owns exactly one output, so extra
/// matches are a contract violation; pick the newest and let the engine fail
/// loudly on a bad payload rather than silently renaming the wrong file.
fn single_output(part: &Path) -> Option<PathBuf> {
    let prefix = format!("{}.", part.file_name()?.to_string_lossy());
    let directory = part.parent()?;
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            let modified = entry.metadata().and_then(|meta| meta.modified()).unwrap_or(std::time::UNIX_EPOCH);
            (modified, entry.path())
        })
        .collect();
    candidates.sort_by_key(|(modified, _)| *modified);
    candidates.pop().map(|(_, path)| path)
}

struct StagingGuard {
    root: PathBuf,
    dir: PathBuf,
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let _ = std::fs::remove_dir(&self.dir);
        let _ = std::fs::remove_dir(&self.root);
    }
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).map(|meta| meta.file_type().is_symlink()).unwrap_or(false)
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).map(|meta| meta.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn command_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let candidate = directory.join(format!("{name}.exe"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
