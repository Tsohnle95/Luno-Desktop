//! Contract tests against a stub yt-dlp: the native helper must build the same
//! argument vector, keep downloads inside the staging directory, and move
//! exactly one output into place.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

struct Fixture {
    root: PathBuf,
    bin: PathBuf,
    helper: PathBuf,
    args: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("luno-helper-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let helper = helper_binary();
        let args = root.join("args.txt");
        Self { root, bin, helper, args }
    }

    fn stub(&self, body: &str) {
        let stub = self.bin.join("yt-dlp");
        std::fs::write(&stub, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n{body}\n", self.args.display())).unwrap();
        exec(&stub);
    }

    fn run(&self, arguments: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
        let mut command = Command::new(&self.helper);
        // The helper itself lives in a shared directory, so the fixture's stub
        // directory must be on PATH for `yt-dlp` discovery.
        command.args(arguments).env(
            "PATH",
            format!("{}:/usr/bin:/bin", self.bin.display()),
        );
        for (key, value) in envs {
            command.env(key, value);
        }
        // Executing a freshly written binary can transiently fail on Linux
        // (ETXTBSY / a not-yet-visible copy on overlay filesystems), so retry
        // briefly instead of flaking the suite.
        let mut last = None;
        for _ in 0..20 {
            match command.output() {
                Ok(output) => return output,
                Err(error) => {
                    last = Some(error);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
        panic!("helper could not be executed: {:?}", last);
    }

    fn recorded(&self) -> String {
        std::fs::read_to_string(&self.args).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// One helper binary per test process, published with a rename so no test can
/// observe a half-written executable.
fn helper_binary() -> PathBuf {
    static HELPER: OnceLock<PathBuf> = OnceLock::new();
    HELPER
        .get_or_init(|| {
            let directory = std::env::temp_dir().join(format!("luno-helper-bin-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let helper = directory.join("luno-download-helper");
            let staging = directory.join("luno-download-helper.tmp");
            std::fs::copy(env!("CARGO_BIN_EXE_luno-download-helper"), &staging).unwrap();
            exec(&staging);
            std::fs::rename(&staging, &helper).unwrap();
            helper
        })
        .clone()
}

fn exec(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).unwrap();
}

fn find_output(arguments: &str) -> Option<PathBuf> {
    arguments.lines().collect::<Vec<_>>().windows(2).find(|pair| pair[0] == "-o").map(|pair| PathBuf::from(&pair[1]))
}

#[test]
fn production_builds_the_reviewed_argument_vector_and_moves_one_file() {
    let fixture = Fixture::new("production");
    fixture.stub(
        r#"out=""
while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; *) shift;; esac; done
printf 'audio-bytes' > "${out%.%(ext)s}.m4a""#,
    );
    let target = fixture.root.join("Artist - Title.m4a");
    let output = fixture.run(&[target.to_str().unwrap(), "ytsearch1:Artist Title"], &[]);
    assert!(output.status.success(), "helper exits 0: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "audio-bytes");
    assert!(!fixture.root.join(".luno-download-staging").exists(), "staging is cleaned");

    let recorded = fixture.recorded();
    let arguments: Vec<&str> = recorded.lines().collect();
    assert_eq!(&arguments[0..4], &["--ignore-config", "--no-playlist", "--newline", "--progress-delta"]);
    for expected in ["--embed-thumbnail", "--embed-metadata", "--convert-thumbnails", "jpg", "-x", "--audio-format", "m4a", "--audio-quality", "0"] {
        assert!(arguments.contains(&expected), "missing {expected} in {arguments:?}");
    }
    assert!(arguments.contains(&"--ppa"), "loudness postprocessor flag");
    assert!(arguments.iter().any(|argument| argument.contains("loudnorm=I=-14")));
    assert!(arguments.iter().any(|argument| argument.ends_with("LUNO_PROGRESS=%(progress._percent_str)s")));
    assert_eq!(arguments[arguments.len() - 1], "ytsearch1:Artist Title", "source is last");
    assert_eq!(arguments[arguments.len() - 2], "--");
    assert_eq!(arguments.iter().filter(|argument| **argument == "-f").count(), 1);
    assert!(arguments.contains(&"bestaudio/best"), "default format selector");
}

#[test]
fn preview_uses_byte_counters_and_skips_audio_postprocessing() {
    let fixture = Fixture::new("preview");
    fixture.stub(
        r#"out=""
while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; *) shift;; esac; done
printf 'preview-bytes' > "${out%.%(ext)s}.webm""#,
    );
    let target = fixture.root.join("preview.webm");
    let output = fixture.run(&[target.to_str().unwrap(), "https://example.test/watch?v=1"], &[("LUNO_PREVIEW", "1")]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "preview-bytes");
    let recorded = fixture.recorded();
    assert!(recorded.contains("LUNO_BYTES="), "preview byte template");
    assert!(!recorded.contains("-x"), "preview does not extract audio");
    assert!(!recorded.contains("--embed-thumbnail"));
}

#[test]
fn missing_arguments_exit_two() {
    let fixture = Fixture::new("missing");
    fixture.stub("exit 0");
    assert_eq!(fixture.run(&[], &[]).status.code(), Some(2));
    let target = fixture.root.join("only-target.m4a");
    assert_eq!(fixture.run(&[target.to_str().unwrap()], &[]).status.code(), Some(2));
    assert!(!target.exists());
}

#[test]
fn failed_download_propagates_and_leaves_no_staging_or_target() {
    let fixture = Fixture::new("failure");
    fixture.stub("exit 7");
    let target = fixture.root.join("failed.m4a");
    assert_eq!(fixture.run(&[target.to_str().unwrap(), "ytsearch1:x"], &[]).status.code(), Some(7));
    assert!(!target.exists());
    assert!(!fixture.root.join(".luno-download-staging").exists());
}

#[test]
fn a_successful_download_without_an_output_file_fails() {
    let fixture = Fixture::new("no-output");
    fixture.stub("exit 0");
    let target = fixture.root.join("empty.m4a");
    assert_eq!(fixture.run(&[target.to_str().unwrap(), "ytsearch1:x"], &[]).status.code(), Some(1));
    assert!(!target.exists());
}

#[test]
fn a_symlinked_staging_root_is_refused() {
    let fixture = Fixture::new("symlink");
    fixture.stub("exit 0");
    let elsewhere = fixture.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, fixture.root.join(".luno-download-staging")).unwrap();
    let target = fixture.root.join("refused.m4a");
    assert_eq!(fixture.run(&[target.to_str().unwrap(), "ytsearch1:x"], &[]).status.code(), Some(1));
    assert!(!target.exists());
}
