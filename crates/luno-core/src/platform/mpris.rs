//! Linux MPRIS2 media-session server.
//!
//! `mpris-server`'s ready-made `Player` cannot update metadata or playback
//! status after `build()`, so this implements the manual `Server` +
//! `RootInterface`/`PlayerInterface` route. Transport methods call the handler
//! (the native shell maps them to engine commands); published state is pushed
//! through an unbounded channel and re-announced with `PropertiesChanged`.
//!
//! Runtime behaviour is exercised on a real Linux desktop; the CI matrix
//! compile-checks it.

#![cfg(target_os = "linux")]

use std::sync::{Arc, Mutex};

use futures::channel::mpsc::{unbounded, UnboundedSender};
use futures::StreamExt;
use mpris_server::{
    async_trait, zbus::fdo, zbus::Result as ZbusResult, LoopStatus, Metadata, PlaybackRate,
    PlaybackStatus, PlayerInterface, Property, RootInterface, Server, Time, TrackId, Volume,
};

use super::media_session::{MediaCommand, NowPlaying};

#[derive(Clone, Debug)]
struct SharedState {
    now: NowPlaying,
    has_track: bool,
    volume: f64,
}

impl Default for SharedState {
    fn default() -> Self {
        Self { now: NowPlaying::default(), has_track: false, volume: 1.0 }
    }
}

impl SharedState {
    fn apply(&mut self, now: NowPlaying) {
        self.has_track = !now.title.is_empty();
        self.now = now;
    }
}

pub struct MprisPlayer {
    state: Arc<Mutex<SharedState>>,
    handler: Arc<dyn Fn(MediaCommand) + Send + Sync>,
}

fn metadata_of(now: &NowPlaying) -> Metadata {
    let mut builder = Metadata::builder().title(now.title.clone());
    if !now.artist.is_empty() {
        builder = builder.artist([now.artist.clone()]);
    }
    if !now.album.is_empty() {
        builder = builder.album(now.album.clone());
    }
    if now.duration_secs > 0.0 {
        builder = builder.length(Time::from_micros((now.duration_secs * 1_000_000.0) as i64));
    }
    builder.build()
}

#[derive(Clone, Debug)]
struct SharedState {
    now: NowPlaying,
    volume: f64,
}

impl Default for SharedState {
    fn default() -> Self {
        Self { now: NowPlaying::default(), volume: 1.0 }
    }
}

pub struct MprisPlayer {
    state: Arc<Mutex<SharedState>>,
    handler: Arc<dyn Fn(MediaCommand) + Send + Sync>,
}

fn metadata_of(now: &NowPlaying) -> Metadata {
    let mut builder = Metadata::builder().title(now.title.clone());
    if !now.artist.is_empty() {
        builder = builder.artist([now.artist.clone()]);
    }
    if !now.album.is_empty() {
        builder = builder.album(now.album.clone());
    }
    if now.duration_secs > 0.0 {
        builder = builder.length(Time::from_micros((now.duration_secs * 1_000_000.0) as i64));
    }
    builder.build()
}

#[async_trait]
impl RootInterface for MprisPlayer {
    async fn raise(&self) -> fdo::Result<()> {
        Ok(())
    }
    async fn quit(&self) -> fdo::Result<()> {
        Ok(())
    }
    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn set_fullscreen(&self, _fullscreen: bool) -> ZbusResult<()> {
        Ok(())
    }
    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn identity(&self) -> fdo::Result<String> {
        Ok("Luno".into())
    }
    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok("luno".into())
    }
    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }
    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }
}

#[async_trait]
impl PlayerInterface for MprisPlayer {
    async fn next(&self) -> fdo::Result<()> {
        (self.handler)(MediaCommand::Next);
        Ok(())
    }
    async fn previous(&self) -> fdo::Result<()> {
        (self.handler)(MediaCommand::Previous);
        Ok(())
    }
    async fn pause(&self) -> fdo::Result<()> {
        (self.handler)(MediaCommand::Pause);
        Ok(())
    }
    async fn play_pause(&self) -> fdo::Result<()> {
        (self.handler)(MediaCommand::Toggle);
        Ok(())
    }
    async fn stop(&self) -> fdo::Result<()> {
        (self.handler)(MediaCommand::Stop);
        Ok(())
    }
    async fn play(&self) -> fdo::Result<()> {
        (self.handler)(MediaCommand::Play);
        Ok(())
    }
    async fn seek(&self, _offset: Time) -> fdo::Result<()> {
        Ok(())
    }
    async fn set_position(&self, _track_id: TrackId, _position: Time) -> fdo::Result<()> {
        Ok(())
    }
    async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Ok(())
    }
    async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
        let state = self.state.lock().map_err(|_| fdo::Error::Failed("state".into()))?;
        Ok(if state.now.playing {
            PlaybackStatus::Playing
        } else if state.has_track {
            PlaybackStatus::Paused
        } else {
            PlaybackStatus::Stopped
        })
    }
    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(LoopStatus::None)
    }
    async fn set_loop_status(&self, _loop_status: LoopStatus) -> ZbusResult<()> {
        Ok(())
    }
    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn set_rate(&self, _rate: PlaybackRate) -> ZbusResult<()> {
        Ok(())
    }
    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn set_shuffle(&self, _shuffle: bool) -> ZbusResult<()> {
        Ok(())
    }
    async fn metadata(&self) -> fdo::Result<Metadata> {
        let state = self.state.lock().map_err(|_| fdo::Error::Failed("state".into()))?;
        Ok(metadata_of(&state.now))
    }
    async fn volume(&self) -> fdo::Result<Volume> {
        let state = self.state.lock().map_err(|_| fdo::Error::Failed("state".into()))?;
        Ok(state.volume)
    }
    async fn set_volume(&self, _volume: Volume) -> ZbusResult<()> {
        Ok(())
    }
    async fn position(&self) -> fdo::Result<Time> {
        let state = self.state.lock().map_err(|_| fdo::Error::Failed("state".into()))?;
        Ok(Time::from_micros((state.now.elapsed_secs * 1_000_000.0) as i64))
    }
    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

pub struct MprisService {
    updates: UnboundedSender<NowPlaying>,
}

impl MprisService {
    pub fn publish(&self, now: NowPlaying) {
        let _ = self.updates.unbounded_send(now);
    }
}

pub fn spawn(handler: Arc<dyn Fn(MediaCommand) + Send + Sync>) -> Result<MprisService, String> {
    let state = Arc::new(Mutex::new(SharedState::default()));
    let (updates, mut receiver) = unbounded::<NowPlaying>();
    let player = MprisPlayer { state: state.clone(), handler };
    std::thread::Builder::new()
        .name("luno-mpris".into())
        .spawn(move || {
            futures::executor::block_on(async move {
                let server = Server::new("luno", player);
                if let Err(error) = server.init().await {
                    eprintln!("[luno-mpris] init failed: {error}");
                    return;
                }
                while let Some(next) = receiver.next().await {
                    if let Ok(mut guard) = state.lock() {
                        guard.now = next;
                    }
                    let _ = server
                        .properties_changed(Property::PlaybackStatus | Property::Metadata)
                        .await;
                }
            });
        })
        .map_err(|error| format!("mpris thread: {error}"))?;
    Ok(MprisService { updates })
}


pub struct MprisService {
    updates: UnboundedSender<NowPlaying>,
}

impl MprisService {
    pub fn publish(&self, now: NowPlaying) {
        let _ = self.updates.unbounded_send(now);
    }
}

/// Starts the MPRIS server on a dedicated thread. The handler receives the
/// transport commands MPRIS clients send (play/pause/toggle/next/previous/stop).
pub fn spawn(handler: Arc<dyn Fn(MediaCommand) + Send + Sync>) -> Result<MprisService, String> {
    let state = Arc::new(Mutex::new(SharedState::default()));
    let (updates, mut receiver) = unbounded::<NowPlaying>();
    let player = MprisPlayer { state: state.clone(), handler };
    std::thread::Builder::new()
        .name("luno-mpris".into())
        .spawn(move || {
            futures::executor::block_on(async move {
                let server = Server::new("luno", player);
                if let Err(error) = server.init().await {
                    eprintln!("[luno-mpris] init failed: {error}");
                    return;
                }
                while let Some(next) = receiver.next().await {
                    if let Ok(mut guard) = state.lock() {
                        guard.apply(next);
                    }
                    let _ = server
                        .properties_changed(Property::PlaybackStatus | Property::Metadata)
                        .await;
                }
            });
        })
        .map_err(|error| format!("mpris thread: {error}"))?;
    Ok(MprisService { updates })
}
