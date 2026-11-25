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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Active,
    Unavailable(&'static str),
}

impl Status {
    pub fn label(self) -> String {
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

#[cfg(not(target_os = "macos"))]
pub fn install(_state: &std::sync::Arc<luno_core::state::AppState>) -> Status {
    Status::Unavailable("SMTC/MPRIS integration is not implemented yet")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_state_the_truth() {
        assert_eq!(Status::Active.label(), "Media keys: active");
        assert!(Status::Unavailable("SMTC/MPRIS integration is not implemented yet").label().contains("unavailable"));
    }
}
