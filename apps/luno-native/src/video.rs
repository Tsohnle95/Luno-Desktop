//! Native song-video surface: the engine stages the MP4; this module decodes
//! it into RGBA frames with the bundled FFmpeg and hands the latest frame to
//! the Slint image property.
//!
//! Video audio is intentionally ignored: the engine owns playback and the web
//! shell renders a muted `<video>` for the same reason. Decoding runs at a
//! fixed 12 fps at 480x270 (letterboxed), so the frame buffer and CPU cost are
//! bounded regardless of the source resolution.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub const FRAME_WIDTH: u32 = 480;
pub const FRAME_HEIGHT: u32 = 270;
pub const FRAME_BYTES: usize = (FRAME_WIDTH * FRAME_HEIGHT * 4) as usize;
pub const FRAME_FPS: u32 = 12;

/// One live decode. Dropping it stops the FFmpeg child and joins the reader.
pub struct FrameSource {
    latest: Arc<Mutex<Option<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<std::process::Child>>,
    thread: Option<JoinHandle<()>>,
}

impl FrameSource {
    /// Starts decoding at `start_ms` (fast input seek). Callers restart the
    /// decoder rather than seeking it, so pause/resume/seek stay simple.
    pub fn spawn(ffmpeg: &Path, video: &Path, start_ms: u64) -> Result<Self, String> {
        let filter = format!(
            "fps={FRAME_FPS},scale={FRAME_WIDTH}:{FRAME_HEIGHT}:force_original_aspect_ratio=decrease,pad={FRAME_WIDTH}:{FRAME_HEIGHT}:(ow-iw)/2:(oh-ih)/2"
        );
        let mut child = Command::new(ffmpeg)
            .args(["-v", "error", "-re"])
            .args(["-ss", &format!("{:.3}", start_ms as f64 / 1000.0)])
            .arg("-i")
            .arg(video)
            .args(["-vf", &filter, "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("ffmpeg could not start: {error}"))?;
        let mut stdout = child.stdout.take().ok_or_else(|| "ffmpeg stdout unavailable".to_string())?;

        let latest = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(child));
        let thread = {
            let latest = latest.clone();
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("luno-video-frames".into())
                .spawn(move || {
                    let mut buffer = vec![0u8; FRAME_BYTES];
                    loop {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if stdout.read_exact(&mut buffer).is_err() {
                            break;
                        }
                        if let Ok(mut slot) = latest.lock() {
                            *slot = Some(buffer.clone());
                        }
                    }
                })
                .map_err(|error| format!("frame reader could not start: {error}"))?
        };
        Ok(Self { latest, stop, child, thread: Some(thread) })
    }

    /// Latest decoded frame, if a new one arrived since the last call.
    pub fn take(&self) -> Option<Vec<u8>> {
        self.latest.lock().ok().and_then(|mut slot| slot.take())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FrameSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode a real one-second test clip with the bundled FFmpeg and require
    /// a full RGBA frame. Skips (with a note) when the binaries are absent.
    #[test]
    fn decodes_a_real_clip_into_one_rgba_frame() {
        let Some(bin) = crate::app::managed_bin_dir() else {
            eprintln!("skipping: managed binaries are not provisioned");
            return;
        };
        let ffmpeg = bin.join("ffmpeg");
        if !ffmpeg.is_file() {
            eprintln!("skipping: bundled ffmpeg is absent");
            return;
        }
        let root = std::env::temp_dir().join(format!("luno-native-video-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let clip = root.join("clip.mp4");
        let status = Command::new(&ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x180:rate=12", "-t", "1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .expect("ffmpeg runs");
        assert!(status.success(), "test clip encodes");
        assert!(clip.is_file());

        let mut source = FrameSource::spawn(&ffmpeg, &clip, 0).expect("decoder starts");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut frame = None;
        while std::time::Instant::now() < deadline {
            if let Some(candidate) = source.take() {
                frame = Some(candidate);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        source.stop();
        let frame = frame.expect("a frame decodes within 10s");
        assert_eq!(frame.len(), FRAME_BYTES, "frame is RGBA at the fixed size");
        assert!(frame.iter().any(|byte| *byte != 0), "frame holds pixels");
        let _ = std::fs::remove_dir_all(&root);
    }
}
