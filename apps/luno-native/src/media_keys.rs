//! Platform media-key integration seam.
//!
//! macOS installs the engine's `MPRemoteCommandCenter` handler today. Windows
//! (SMTC) and Linux (MPRIS/D-Bus) have no implementation yet, so the shell
//! reports the truth rather than silently dropping transport keys. Each
//! platform keeps the same contract: map a transport event to
//! `AppState::handle_media_key`, which owns the status-aware playback policy.
//!
//! Integration points for the missing platforms:
//! - Windows: create a message-only window (WM_APP), own a
//!   `SystemMediaTransportControls` session, and publish metadata/timeline from
//!   the playback snapshot. Sessions must be released on shutdown.
//! - Linux: serve `org.mpris.MediaPlayer2` + `…​.Player` over the session bus
//!   (the `mpris` crate over `zbus`), replying to Play/Pause/Next/Previous and
//!   publishing metadata from the playback snapshot.

/// Whether this platform can receive hardware/OS transport keys.
// `Unavailable` is only constructed on Windows/Linux, so it looks dead on macOS.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Active,
    Unavailable(String),
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Status::Active => "Media keys: active".into(),
            Status::Unavailable(reason) => format!("Media keys: unavailable — {reason}"),
        }
    }
}

#[cfg(target_os = "macos")]
pub fn install(state: &std::sync::Arc<luno_core::state::AppState>) -> Status {
    let key_state = state.clone();
    let keys = luno_core::media_keys::MediaKeys::install(std::sync::Arc::new(move |key| key_state.handle_media_key(key)));
    std::mem::forget(keys);
    Status::Active
}

#[cfg(target_os = "linux")]
static PLAYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
static MPRIS: std::sync::OnceLock<std::sync::Mutex<Option<luno_core::platform::mpris::MprisService>>> =
    std::sync::OnceLock::new();

/// Linux: serve MPRIS2 and route its transport calls into the engine.
#[cfg(target_os = "linux")]
pub fn install(state: &std::sync::Arc<luno_core::state::AppState>) -> Status {
    use luno_core::contracts::events::Command;
    use luno_core::platform::media_session::MediaCommand;
    use std::sync::atomic::Ordering;

    let state = state.clone();
    let handler = std::sync::Arc::new(move |command: MediaCommand| {
        let playing = PLAYING.load(Ordering::Acquire);
        let command = match command {
            MediaCommand::Toggle if playing => Command::Pause,
            MediaCommand::Toggle => Command::Resume,
            MediaCommand::Play => Command::Resume,
            MediaCommand::Pause => Command::Pause,
            MediaCommand::Next => Command::Next,
            MediaCommand::Previous => Command::Previous,
            MediaCommand::Stop => Command::Pause,
        };
        crate::app::transport(&state, command);
    });
    match luno_core::platform::mpris::spawn(handler) {
        Ok(service) => {
            let _ = MPRIS.set(std::sync::Mutex::new(Some(service)));
            Status::Active
        }
        Err(reason) => Status::Unavailable(reason),
    }
}

/// Linux: publication hook; a no-op elsewhere.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn publish(now: luno_core::platform::media_session::NowPlaying) {
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        PLAYING.store(now.playing, Ordering::Release);
        if let Some(service) = MPRIS.get() {
            if let Ok(guard) = service.lock() {
                if let Some(service) = guard.as_ref() {
                    service.publish(now);
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = now;
    }
}

#[cfg(target_os = "windows")]
pub fn install(_state: &std::sync::Arc<luno_core::state::AppState>) -> Status {
    Status::Unavailable("SMTC integration is not implemented yet".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_state_the_truth() {
        assert_eq!(Status::Active.label(), "Media keys: active");
        assert!(Status::Unavailable("SMTC integration is not implemented yet".into()).label().contains("unavailable"));
    }
}
