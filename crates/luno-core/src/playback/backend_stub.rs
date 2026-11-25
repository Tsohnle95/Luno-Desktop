//! Silent audio backend for non-macOS targets.
//!
//! Windows (WASAPI) and Linux (ALSA/PipeWire) output land in P5.2/P5.3. Until
//! then this stub satisfies the `AudioBackend` contract so the engine compiles
//! and all non-audio behaviour (scanning, queue policy, downloads, artwork)
//! can be tested on every platform. It advances no clock and emits no sound.

#![cfg(not(target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::backend::{AudioBackend, BackendError, OutputFormat, TrackInfo};

#[derive(Debug, Default)]
pub struct SilentBackend {
    path: Option<PathBuf>,
    duration: Option<Duration>,
    position: Duration,
    playing: bool,
}

impl AudioBackend for SilentBackend {
    fn load(&mut self, path: &Path) -> Result<TrackInfo, BackendError> {
        self.path = Some(path.to_path_buf());
        self.duration = None;
        self.position = Duration::ZERO;
        self.playing = false;
        Ok(TrackInfo { path: path.to_path_buf(), duration: None, format: OutputFormat::default() })
    }

    fn set_volume(&mut self, _volume: f32) {}

    fn play(&mut self) -> Result<(), BackendError> {
        self.playing = true;
        Ok(())
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        self.playing = false;
        Ok(())
    }

    fn seek(&mut self, position: Duration) -> Result<(), BackendError> {
        self.position = match self.duration {
            Some(duration) => position.min(duration),
            None => position,
        };
        Ok(())
    }

    fn position(&self) -> Result<Duration, BackendError> {
        Ok(self.position)
    }

    fn duration(&self) -> Result<Option<Duration>, BackendError> {
        Ok(self.duration)
    }

    fn is_finished(&self) -> Option<bool> {
        Some(false)
    }

    fn stop(&mut self) {
        self.playing = false;
    }

    fn shutdown(&mut self) {
        self.playing = false;
        self.path = None;
    }
}
