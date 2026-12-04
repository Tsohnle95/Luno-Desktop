use crate::contracts::{
    events::{
        Command, CommandEnvelope, Event, EventEnvelope, RepeatMode as ContractRepeatMode, RootStatus, ShutdownEnvelope, ShutdownState,
    },
    types::{
        ContractError, DiscoverSnapshot, DownloadPhase, ErrorCode, Generation, JobId, LibrarySnapshot, Playlist,
        PlaylistId, PreviewSeed, PreviewSnapshot, SaveState, SaveStateKind, SessionId, Track,
        TrackId, CONTRACT_VERSION, MAX_PREVIEW_SEEDS, MAX_SAFE_EVENT_ID,
    },
};
use crate::domain::identity::TrackMetadata;
use crate::discovery::service::{
    DiscoveryError, DiscoveryResult, DiscoveryService, Recommendation,
};
use crate::download::coordinator::DownloadCoordinator;
use crate::download::markers::Markers;
use crate::download::promotion::{promote_output, CollisionPolicy, PromotionError, Validation};
use crate::library::artwork::TrackArtwork;
use crate::library::artwork_search::{ArtworkCandidate, ArtworkSearchService};
use crate::library::favorites::Favorites;
use crate::library::scanner::{OsFileSystem, ScanOutcome};
use crate::preview::assets::PreviewAssetStore;
use crate::preview::discover_mode::{DiscoverAction, DiscoverMode, ReadyAsset};
use crate::preview::session::{Handoff, PreviewSession, SessionAction};
use crate::runtime::preview_worker::{prepare_preview_with_progress, PreviewCompletion};
use crate::playback::backend::{AudioBackend, BackendError};
#[cfg(test)]
use crate::playback::backend::FakeBackend;
#[cfg(not(test))]
use crate::playback::backend_adapter::CpalSymphoniaBackend;
use crate::process::supervisor::{ProcessRegistry, Supervisor};
use crate::playback::{clock::PlaybackClock, queue::QueueState, recovery::FailureRecovery};
use crate::runtime::task_registry::{
    CancellationToken, ShutdownReport, SpawnError, TaskHandle, TaskRegistry, TaskSpec,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Arc as StdArc;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Mutex, RwLock,
};
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStatus {
    NotRun,
    Skipped {
        reason: String,
    },
    Completed {
        warnings: usize,
        snapshot_created: bool,
        removed_previews: usize,
    },
    Failed {
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    /// Minimal valid 44.1 kHz stereo PCM WAV (mirrors the gate3 fixture).
    fn write_wav_fixture(path: &std::path::Path) -> std::path::PathBuf {
        let sample_rate = 44_100u32;
        let channels = 2u16;
        let bits = 16u16;
        // 30 s of audio: a fixture that ends too quickly lets a delayed
        // heartbeat auto-advance the queue mid-test.
        let frames = 44_100u32 * 30;
        let data_size = frames * channels as u32 * (bits as u32 / 8);
        let mut wav = Vec::with_capacity(44 + data_size as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_size).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
        wav.extend_from_slice(&(channels * 2).to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        for frame in 0..frames {
            let sample = (((frame * 440) % sample_rate) as i16).to_le_bytes();
            wav.extend_from_slice(&sample);
            wav.extend_from_slice(&sample);
        }
        std::fs::write(path, wav).unwrap();
        path.to_path_buf()
    }
    use super::*;

    #[cfg(target_os = "macos")]
    #[derive(Clone, Default)]
    struct PlaybackProbe(Arc<Mutex<PlaybackProbeState>>);

    #[cfg(target_os = "macos")]
    #[derive(Default)]
    struct PlaybackProbeState {
        path: Option<PathBuf>,
        position: Duration,
        loads: usize,
        stops: usize,
        playing: bool,
        finished: bool,
    }

    #[cfg(target_os = "macos")]
    impl PlaybackProbe {
        fn snapshot(&self) -> (Option<PathBuf>, Duration, usize, usize, bool) {
            let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            (state.path.clone(), state.position, state.loads, state.stops, state.playing)
        }

        fn set_finished(&self, finished: bool) {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).finished = finished;
        }
    }

    #[cfg(target_os = "macos")]
    impl AudioBackend for PlaybackProbe {
        fn load(&mut self, path: &Path) -> Result<crate::playback::backend::TrackInfo, BackendError> {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.path = Some(path.to_path_buf());
            state.position = Duration::ZERO;
            state.loads += 1;
            state.playing = false;
            Ok(crate::playback::backend::TrackInfo {
                path: path.to_path_buf(),
                duration: Some(Duration::from_secs(120)),
                format: crate::playback::backend::OutputFormat::default(),
            })
        }
        fn play(&mut self) -> Result<(), BackendError> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).playing = true;
            Ok(())
        }
        fn pause(&mut self) -> Result<(), BackendError> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).playing = false;
            Ok(())
        }
        fn seek(&mut self, position: Duration) -> Result<(), BackendError> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).position = position;
            Ok(())
        }
        fn position(&self) -> Result<Duration, BackendError> {
            Ok(self.0.lock().unwrap_or_else(|e| e.into_inner()).position)
        }
        fn duration(&self) -> Result<Option<Duration>, BackendError> {
            Ok(Some(Duration::from_secs(120)))
        }
        fn is_finished(&self) -> Option<bool> {
            Some(self.0.lock().unwrap_or_else(|e| e.into_inner()).finished)
        }
        fn stop(&mut self) {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.stops += 1;
            state.playing = false;
        }
    }

    #[cfg(target_os = "macos")]
    fn wait_for_current_track(state: &AppState, track_id: &TrackId) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            let current = state.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let playing = *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) == crate::contracts::types::PlaybackStatus::Playing;
            if current.as_ref() == Some(track_id) && playing { return; }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {track_id:?} to start");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stale_eof_heartbeat_and_load_error_cannot_replace_a_made_for_you_selection() {
        let root = unique_home("playback-owner-race");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 8);
        let old = TrackId::new("old-audible").unwrap();
        let selected = TrackId::new("made-for-you-selection").unwrap();
        let after = TrackId::new("next-in-context").unwrap();
        let old_path = root.join("old.m4a");
        let selected_path = root.join("selected.m4a");
        let after_path = root.join("after.m4a");
        for path in [&old_path, &selected_path, &after_path] { std::fs::write(path, b"fixture").unwrap(); }
        state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).extend([
            (old.clone(), old_path.clone()),
            (selected.clone(), selected_path.clone()),
            (after.clone(), after_path),
        ]);
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(vec![old.clone(), selected.clone(), after.clone()], 0);
        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(&old_path).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap_or_else(|e| e.into_inner()) = Box::new(probe.clone());
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(old.clone());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
        *state.clock.lock().unwrap_or_else(|e| e.into_inner()) = Some(PlaybackClock::new(Some(Duration::from_secs(120))));
        state.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut().unwrap().start(0.0);
        let old_owner = *state.playback_owner.lock().unwrap_or_else(|e| e.into_inner());
        probe.set_finished(true);

        state.play_with_context_from(selected.clone(), vec![old.clone(), selected.clone(), after], None).unwrap();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&selected));
        assert!(!state.heartbeat_tick(old_owner, &old).unwrap(), "a tick already in flight must retire after the click claims playback");
        assert!(!state.recover_from_backend_error_if_owner(BackendError::Decode("late old-track failure".into()), old_owner), "a superseded decoder error must not run failure-recovery against the new queue");

        probe.set_finished(false);
        wait_for_current_track(&state, &selected);
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&selected));
        assert_eq!(probe.snapshot().0.as_deref(), Some(selected_path.as_path()));
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stale_recommendation_action_cannot_reclaim_audio_after_library_selection() {
        let root = unique_home("preview-owner-race");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 8);
        let seed = TrackId::new("preview-seed").unwrap();
        let selected = TrackId::new("library-selection").unwrap();
        let recommendation = TrackId::new("stale-recommendation").unwrap();
        let seed_path = root.join("seed.m4a");
        let selected_path = root.join("selected.m4a");
        std::fs::write(&seed_path, b"fixture").unwrap();
        std::fs::write(&selected_path, b"fixture").unwrap();
        state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).extend([
            (seed.clone(), seed_path.clone()),
            (selected.clone(), selected_path.clone()),
        ]);
        let physical = vec![seed.clone(), selected.clone()];
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(physical.clone(), 0);
        let recommendation_path = state.preview_store.lock().unwrap_or_else(|e| e.into_inner()).ready_path(&recommendation.0).unwrap();
        std::fs::write(&recommendation_path, b"ID3 fixture").unwrap();
        let mut preview = PreviewSession::start(1, physical, 0, vec![recommendation.clone()], &recommendation).unwrap();
        assert_eq!(preview.prepared_asset(1, recommendation.clone(), recommendation_path), SessionAction::Play(recommendation.clone()));
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(preview);

        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(&seed_path).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap_or_else(|e| e.into_inner()) = Box::new(probe.clone());
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(seed.clone());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;

        state.play_with_context_from(selected.clone(), vec![seed, selected.clone()], None).unwrap();
        state.handle_session_action(SessionAction::Play(recommendation), 1);
        wait_for_current_track(&state, &selected);
        assert_eq!(probe.snapshot().0.as_deref(), Some(selected_path.as_path()));
        assert_eq!(probe.snapshot().2, 2, "the stale recommendation must not cause a third backend load");
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn discover_exhaustion_restores_the_physical_successor_and_clears_recommendation_identity() {
        let state = AppState::new(1);
        let seed = TrackId::new("physical-seed").unwrap();
        let next = TrackId::new("physical-next").unwrap();
        let after = TrackId::new("physical-after").unwrap();
        let physical = vec![seed.clone(), next.clone(), after];
        let recommendations = vec![
            TrackId::new("recommendation-one").unwrap(),
            TrackId::new("recommendation-two").unwrap(),
        ];
        let mut mode = DiscoverMode::new_anchored(
            12,
            physical.clone(),
            0,
            recommendations.clone(),
            Some(&recommendations[1]),
            None,
        )
        .unwrap();
        mode.enable();
        let projected = mode.projected_queue();
        let next_projected_index = projected.iter().position(|id| id == &next).unwrap();
        state
            .playback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .project(projected, next_projected_index);
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(recommendations[1].clone());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
        *state.discover_seeds.lock().unwrap_or_else(|e| e.into_inner()) = recommendations
            .iter()
            .enumerate()
            .map(|(index, _)| PreviewSeed {
                artist: "Fixture artist".into(),
                title: format!("Recommendation {index}"),
            })
            .collect();
        *state.discover.lock().unwrap_or_else(|e| e.into_inner()) = Some(mode);

        // The physical successor has started, but the old recommendation is
        // still the last confirmed audible identity during this callback.
        state.discover_track_started(&next);

        let playback = state.playback.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(playback.queue(), physical.as_slice());
        assert_eq!(playback.current_index(), Some(1));
        drop(playback);
        assert!(state.discover_snapshot().is_some_and(|snapshot| !snapshot.enabled));

        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(next.clone());
        assert_eq!(
            state
                .playback_snapshot(
                    crate::contracts::types::PlaybackStatus::Playing,
                    Duration::ZERO,
                    None,
                )
                .audible_track_id,
            Some(next),
            "the next seed must resolve to the physical library track after handoff",
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn discovery_toggle_preserves_preview_audio_and_switches_next_previous_policy() {
        let root = unique_home("discover-policy");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let store = PreviewAssetStore::at(root.join("previews")).unwrap();
        let state = AppState::with_preview_store(store, 8);
        let seeds: Vec<PreviewSeed> = (0..5)
            .map(|index| PreviewSeed { artist: "Fixture Artist".into(), title: format!("Recommendation {index}") })
            .collect();
        let ids = AppState::preview_ids(&seeds).unwrap();
        let preview_paths: Vec<_> = ids.iter().map(|id| {
            let path = state.preview_store.lock().unwrap_or_else(|e| e.into_inner()).ready_path(&id.0).unwrap();
            std::fs::write(&path, b"ID3 fixture recommendation audio").unwrap();
            path
        }).collect();
        let seed = TrackId::new("physical-seed").unwrap();
        let next = TrackId::new("physical-next").unwrap();
        let physical = vec![seed.clone(), next.clone()];
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(physical.clone(), 0);
        let seed_path = root.join("seed.m4a");
        let next_path = root.join("next.m4a");
        std::fs::write(&seed_path, b"fixture").unwrap();
        std::fs::write(&next_path, b"fixture").unwrap();
        state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).extend([
            (seed.clone(), seed_path.clone()),
            (next.clone(), next_path),
        ]);

        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(&seed_path).unwrap();
        backend.seek(Duration::from_secs(7)).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap_or_else(|e| e.into_inner()) = Box::new(probe.clone());
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(ids[2].clone());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
        *state.clock.lock().unwrap_or_else(|e| e.into_inner()) = Some(PlaybackClock::new(Some(Duration::from_secs(120))));
        if let Some(clock) = state.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.start(7.0); }
        let mut preview = PreviewSession::start(1, physical.clone(), 0, ids.clone(), &ids[2]).unwrap();
        assert!(matches!(preview.prepared_asset(1, ids[2].clone(), preview_paths[2].clone()), SessionAction::Play(_)));
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(preview);

        state.discover_enable(&seeds).expect("Discover should enable");
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&ids[2]));
        assert!(state.preview_snapshot().is_some_and(|snapshot| snapshot.active));
        assert_eq!(probe.snapshot(), (Some(seed_path), Duration::from_secs(7), 1, 0, true), "enabling Discovery must not reload or stop current output");
        assert_eq!(state.playback_snapshot(crate::contracts::types::PlaybackStatus::Playing, Duration::from_secs(7), None).audible_track_id, Some(ids[2].clone()));

        let projected = state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue().to_vec();
        let selected_index = projected.iter().position(|id| id == &ids[3]).unwrap();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(projected.clone(), selected_index);
        state.discover_sync_queue();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&ids[3]), "an asset completion must not undo a pending Discover selection");
        state.handle_session_action(SessionAction::Play(ids[2].clone()), 1);
        assert_eq!(probe.snapshot().2, 1, "a late focused completion must not restart the older recommendation");
        let old_index = projected.iter().position(|id| id == &ids[2]).unwrap();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(projected, old_index);

        state.next_track().expect("Discovery Next should work");
        wait_for_current_track(&state, &ids[3]);
        state.previous_track().expect("Discovery Previous should work");
        wait_for_current_track(&state, &ids[2]);
        probe.0.lock().unwrap_or_else(|e| e.into_inner()).position = Duration::from_secs(9);
        state.discover_disable().expect("Discovery should disable");
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue(), physical.as_slice());
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&seed));
        assert_eq!(state.current_track.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), Some(&ids[2]));
        assert_eq!(state.playback_snapshot(crate::contracts::types::PlaybackStatus::Playing, Duration::from_secs(9), None).audible_track_id, Some(ids[2].clone()), "restoring the library queue must retain audible recommendation identity");
        assert!(state.preview_snapshot().is_some_and(|snapshot| snapshot.active), "the focused session remains available for physical-queue handoff");
        assert_eq!(probe.snapshot().1, Duration::from_secs(9), "disabling Discovery must preserve the live playback position");
        assert_eq!(probe.snapshot().3, 0, "a policy toggle must not stop the backend");
        assert_eq!(probe.snapshot().2, 3, "a policy toggle must not reload the seed or recommendation");

        state.next_track().expect("off-mode Next should use the physical queue");
        wait_for_current_track(&state, &next);
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&next));
        state.previous_track().expect("off-mode Previous should use the physical queue");
        wait_for_current_track(&state, &seed);
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&seed));
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn editing_the_queue_exits_discover_and_keeps_the_physical_edit() {
        let root = unique_home("discover-queue-edit");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 8);
        let seed = TrackId::new("seed").unwrap();
        let after = TrackId::new("after").unwrap();
        let inserted = TrackId::new("inserted").unwrap();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(vec![seed.clone(), after.clone()], 0);
        let seeds = vec![PreviewSeed { artist: "Fixture".into(), title: "Recommendation".into() }];

        state.discover_enable(&seeds).unwrap();
        state.queue_insert(vec![inserted.clone()], true).unwrap();
        assert!(!state.discover.lock().unwrap().as_ref().unwrap().is_active());
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue(), &[seed.clone(), inserted.clone(), after.clone()]);

        state.discover_enable(&seeds).unwrap();
        // Remove a PHYSICAL track: the projected recommendation tail is a
        // temporary item and the engine intentionally refuses to edit it
        // ("temporary recommendations cannot be edited in the queue"). Using the
        // last index made this test depend on whether background adoption had
        // already appended recommendations, which raced.
        let physical = state
            .playback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue()
            .iter()
            .position(|id| id == &after)
            .expect("physical replacement is still queued");
        state.queue_remove(physical).unwrap();
        state.discover_sync_queue();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue(), &[seed, inserted]);
        assert!(!state.discover.lock().unwrap().as_ref().unwrap().is_active());
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn preview_next_starts_an_already_prepared_recommendation() {
        let root = unique_home("preview-next-ready");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 8);
        let seed = TrackId::new("seed").unwrap();
        let first = TrackId::new("first").unwrap();
        let second = TrackId::new("second").unwrap();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(vec![seed.clone()], 0);
        let (first_path, second_path) = {
            let store = state.preview_store.lock().unwrap_or_else(|e| e.into_inner());
            (store.ready_path(&first.0).unwrap(), store.ready_path(&second.0).unwrap())
        };
        std::fs::write(&first_path, b"fixture").unwrap();
        std::fs::write(&second_path, b"fixture").unwrap();
        let mut session = PreviewSession::start(1, vec![seed], 0, vec![first.clone(), second.clone()], &first).unwrap();
        assert!(matches!(session.prepared_asset(1, first.clone(), first_path), SessionAction::Play(_)));
        assert!(matches!(session.prepared_asset(1, second.clone(), second_path.clone()), SessionAction::Wait(_)));
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
        let probe = PlaybackProbe::default();
        *state.audio.lock().unwrap_or_else(|e| e.into_inner()) = Box::new(probe.clone());

        state.preview_step(true).unwrap();
        wait_for_current_track(&state, &second);
        assert_eq!(probe.snapshot().0, Some(second_path));
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn removing_current_queue_row_retires_focused_preview() {
        let root = unique_home("remove-preview-current");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 8);
        let seed = TrackId::new("seed").unwrap();
        let next = TrackId::new("next").unwrap();
        let recommendation = TrackId::new("recommendation").unwrap();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(vec![seed.clone(), next.clone()], 0);
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) =
            PreviewSession::start(1, vec![seed, next.clone()], 0, vec![recommendation.clone()], &recommendation);
        let next_path = root.join("next.m4a");
        std::fs::write(&next_path, b"fixture").unwrap();
        state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).insert(next.clone(), next_path);
        *state.audio.lock().unwrap_or_else(|e| e.into_inner()) = Box::new(PlaybackProbe::default());

        state.queue_remove(0).unwrap();
        assert!(!state.preview_snapshot().unwrap().active);
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&next));
        wait_for_current_track(&state, &next);
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn discovery_waits_only_for_live_preview_work_for_the_same_key() {
        let physical = vec![TrackId::new("physical-seed").unwrap()];
        let recommendations: Vec<_> = (0..6).map(|index| TrackId::new(format!("recommendation-{index}")).unwrap()).collect();
        let mut session = PreviewSession::start_prefetch(7, physical, 0, recommendations.clone()).unwrap();
        assert!(AppState::preview_session_owns_discover_work(&session, &[], &recommendations[0]));
        assert!(!AppState::preview_session_owns_discover_work(&session, &[], &recommendations[5]));
        assert!(AppState::preview_session_owns_discover_work(
            &session,
            &["preview-7-recommendation-5".into()],
            &recommendations[5],
        ), "an already-raised helper remains the preview session's work after its window moves");

        session.failed_asset(7, &recommendations[0]);
        assert!(!AppState::preview_session_owns_discover_work(&session, &[], &recommendations[0]));
        assert!(AppState::preview_session_owns_discover_work(&session, &[], &recommendations[1]));
    }

    /// Ownership guard truth table for staging-worker completion (2026-08-24
    /// night): a finishing worker may publish only into an empty slot, its
    /// OWN placeholder, or a slot nothing newer claimed. Overwriting a newer
    /// claim for ANOTHER track stranded the UI on stale results and made real
    /// ones (e.g. Unavailable) vanish behind the staleness filter.
    #[test]
    fn completion_may_publish_ownership_rules() {
        fn video(track: &str, generation: u64) -> crate::contracts::events::VideoState {
            crate::contracts::events::VideoState {
                track_id: Some(TrackId::new(track).expect("id")),
                source_url: None,
                staged_path: None,
                status: crate::contracts::events::VideoStatus::Loading,
                position_ms: 0,
                download_progress: None,
                revision: None,
                fullscreen: false,
                generation: Generation(generation),
            }
        }
        let worker_track = TrackId::new("t-worker").expect("id");
        // Empty slot: always publish.
        assert!(completion_may_publish(None, &worker_track, 7));
        // Own placeholder (any generation): publish.
        assert!(completion_may_publish(Some(&video("t-worker", 3)), &worker_track, 7));
        // Another track with an OLDER generation: publish (we are newer).
        assert!(completion_may_publish(Some(&video("t-other", 5)), &worker_track, 7));
        // Another track with a NEWER generation (a newer claim): DO NOT publish.
        assert!(!completion_may_publish(Some(&video("t-other", 9)), &worker_track, 7));
    }

    #[test]
    fn video_target_uses_the_active_selection_owner() {
        let id = |value: &str| Some(TrackId::new(value).unwrap());
        assert_eq!(
            selected_video_target(true, id("discover-item"), None, id("projected-selection"), id("old-audible")),
            id("projected-selection"),
            "Discover's projected selection wins over the last audible track",
        );
        assert_eq!(
            selected_video_target(false, None, id("focused-preview"), id("library-seed"), id("old-audible")),
            id("focused-preview"),
            "a focused recommendation owns video staging outside the physical queue",
        );
        assert_eq!(
            selected_video_target(false, None, None, id("pending-library-selection"), id("old-audible")),
            id("pending-library-selection"),
            "a pending library load must stage its selected row rather than the previous output",
        );
        assert_eq!(selected_video_target(false, None, None, None, id("old-audible")), id("old-audible"));
    }

    #[test]
    fn heal_track_id_recovers_collision_flipped_ids() {
        fn map(entries: &[&str]) -> std::collections::BTreeMap<TrackId, PathBuf> {
            entries.iter().map(|id| (TrackId::new(*id).expect("id"), PathBuf::from(format!("/lib/{id}")))).collect()
        }
        let requested = TrackId::new("metadata:magnatron-starfighter:0").expect("id");
        // Canonical copy won a rescan: the exact base now exists.
        let library = map(&["metadata:magnatron-starfighter:0", "metadata:other-song:0"]);
        assert_eq!(heal_track_id(&library, &requested), Some(requested.clone()));
        // The clicked row GAINED a discriminator (one suffixed sibling).
        let library = map(&["metadata:magnatron-starfighter:0#1a2b3c4d", "metadata:other-song:0"]);
        assert_eq!(heal_track_id(&library, &requested), Some(TrackId::new("metadata:magnatron-starfighter:0#1a2b3c4d").expect("id")));
        // A stale SUFFIX resolves back to the canonical copy.
        let stale = TrackId::new("metadata:magnatron-starfighter:0#deadbeef").expect("id");
        let library = map(&["metadata:magnatron-starfighter:0", "metadata:other-song:0"]);
        assert_eq!(heal_track_id(&library, &stale), Some(TrackId::new("metadata:magnatron-starfighter:0").expect("id")));
        // AMBIGUOUS siblings must still fail — never guess between copies.
        let library = map(&["metadata:magnatron-starfighter:0#1a2b3c4d", "metadata:magnatron-starfighter:0#deadbeef"]);
        assert_eq!(heal_track_id(&library, &requested), None);
        // No relatives at all.
        let library = map(&["metadata:other-song:0"]);
        assert_eq!(heal_track_id(&library, &requested), None);
    }

    /// RED repro (2026-08-23): search shows a song row, clicking it errors
    /// "track is not available locally". Track IDs are filename-derived; when
    /// two files share a stem, whichever the scan visits FIRST keeps the plain
    /// id and the other gets `#hash`. Unsorted orders by mtime, so touching or
    /// re-downloading one copy flips plain-id ownership on the next scan —
    /// every previously-rendered row/queue entry silently stops resolving.
    #[test]
    fn duplicate_stem_ids_stay_stable_when_no_files_change() {
        use std::fs;
        let state = AppState::new(1);
        let root = std::env::temp_dir().join(format!("luno-dup-stem-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Unsorted")).unwrap();
        fs::write(root.join("Unsorted/Dup Artist - Same Song.mp3"), b"a").unwrap();
        fs::write(root.join("Unsorted/Dup Artist - Same Song.m4a"), b"b").unwrap();
        state.set_scan_roots(vec![root.clone()]);

        // Scan 1: capture both derived ids.
        let generation = state.scan_async().expect("scan accepted");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state.library().tracks.len() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let first: Vec<String> = state.library().tracks.iter().map(|t| t.id.0.clone()).collect();
        assert_eq!(first.len(), 2, "both files must appear after scan 1");
        assert!(first.iter().any(|id| id.contains('#')), "collision must be discriminated");

        // No file added/removed — only mtimes change (touch one copy).
        let mp3 = root.join("Unsorted/Dup Artist - Same Song.mp3");
        let m4a = root.join("Unsorted/Dup Artist - Same Song.m4a");
        let older = fs::metadata(&mp3).unwrap().modified().unwrap();
        fs::write(&m4a, b"b2").unwrap(); // newer mtime for the m4a

        let _ = state.scan_async().expect("scan 2 accepted");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let second: Vec<String> = state.library().tracks.iter().map(|t| t.id.0.clone()).collect();
            if second.len() == 2 && second != first && std::time::Instant::now() < deadline {
                break;
            }
            if second.len() != 2 && std::time::Instant::now() >= deadline {
                panic!("library lost tracks after rescan");
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let second: Vec<String> = state.library().tracks.iter().map(|t| t.id.0.clone()).collect();
        assert_eq!(second.len(), 2, "both files must still exist after rescan");
        assert_eq!(
            first,
            second,
            "track ids must be stable across rescans when no files are added or removed"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_surviving_duplicate_keeps_its_id_and_discover_anchor_after_sibling_removal() {
        let state = AppState::new(1);
        let removed = PathBuf::from("/music/Unsorted/Dup Artist - Same Song.mp3");
        let survivor = PathBuf::from("/music/Unsorted/Dup Artist - Same Song.m4a");
        state.replace_library(
            Generation(1),
            BTreeMap::from([(String::from("Unsorted"), vec![removed.clone(), survivor.clone()])]),
        );

        let survivor_id = state
            .track_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, path)| *path == &survivor)
            .map(|(id, _)| id.clone())
            .expect("surviving duplicate must be indexed");
        assert!(
            survivor_id.0.contains('#'),
            "second copy starts with a path discriminator"
        );

        state
            .playback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(vec![survivor_id.clone()], 0);
        let recommendation = TrackId::new("preview:fixture-recommendation").unwrap();
        let mut discover = DiscoverMode::new(
            1,
            vec![survivor_id.clone()],
            0,
            vec![recommendation],
        )
        .expect("Discover captures the physical queue");
        discover.enable();
        let (projected, index) = discover.projected();
        state
            .playback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .project(projected.clone(), index);
        *state.discover.lock().unwrap_or_else(|e| e.into_inner()) = Some(discover);

        // The first duplicate disappears. The survivor used to be promoted
        // from `base#path` to `base`, which stranded both the live queue and
        // Discover's captured physical queue on the old id.
        let snapshot = state.replace_library(
            Generation(2),
            BTreeMap::from([(String::from("Unsorted"), vec![survivor.clone()])]),
        );

        assert_eq!(
            state
                .track_paths
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&survivor_id),
            Some(&survivor),
            "a surviving path must retain the ID already held by playback",
        );
        assert!(snapshot.tracks.iter().any(|track| track.id == survivor_id));
        let queue_after_rescan = state
            .playback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue()
            .to_vec();
        assert_eq!(
            queue_after_rescan,
            projected,
            "the projected queue keeps its physical anchor resolvable",
        );
        assert_eq!(
            state
                .discover
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .unwrap()
                .physical_queue(),
            &[survivor_id],
        );
    }

    /// Video mode must survive a save→load round trip and the backend-side
    /// toggle must persist immediately.
    #[test]
    fn video_mode_round_trips_through_settings() {
        let state = AppState::new(1);
        let home = std::env::temp_dir().join(format!("luno-video-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();

        // Backend-side toggle persists without any frontend round-trip.
        state.set_video_mode(true).expect("toggle accepted");
        let raw = std::fs::read_to_string(home.join(".luno_config.json"));
        // No settings home captured yet -> nothing written; capture it first.
        assert!(raw.is_err(), "nothing should persist before load_config");
        *state.settings_home.lock().unwrap_or_else(|e| e.into_inner()) = Some(home.clone());
        state.set_video_mode(false).expect("toggle accepted");
        let raw = std::fs::read_to_string(home.join(".luno_config.json")).unwrap();
        assert!(raw.contains("\"video_mode\": false"), "disabled mode persisted: {raw}");

        // Legacy reader accepts an existing file that carries video_mode.
        std::fs::write(
            home.join(".luno_config.json"),
            r#"{"music_root": "/", "video_mode": true}"#,
        )
        .unwrap();
        let config = crate::persistence::legacy::read_config(&home.join(".luno_config.json")).unwrap();
        assert_eq!(config.video_mode, Some(true));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn settings_round_trip_through_disk() {
        use crate::contracts::types::SettingsInput;

        let home = std::env::temp_dir().join(format!("luno-settings-round-trip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let music = home.join("music");
        std::fs::create_dir_all(&music).unwrap();

        let state = AppState::new(1);
        state
            .save_settings(
                home.clone(),
                SettingsInput {
                    music_root: Some(music.display().to_string()),
                    auto_discovery: Some(true),
                    volume: Some(0.42),
                    sleep_timer: None,
                    global_keys: Some(false),
                    favorite_songs: Vec::new(),
                    video_mode: Some(true),
                    youtube_cookies_browser: Some("firefox".into()),
                },
            )
            .expect("settings saved");

        // A fresh engine reads the same values back from disk.
        let reloaded = AppState::new(2);
        let value = reloaded
            .dispatch(crate::contracts::events::CommandEnvelope {
                version: 1,
                request_id: "round-trip-reload".into(),
                command: Command::LoadSettings { home: home.display().to_string() },
            })
            .expect("settings reloaded");
        assert_eq!(value.get("volume").and_then(|v| v.as_f64()), Some(0.42));
        assert_eq!(value.get("auto_discovery").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(value.get("global_keys").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(value.get("video_mode").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            value.get("youtube_cookies_browser").and_then(|v| v.as_str()),
            Some("firefox")
        );
        assert_eq!(reloaded.scan_roots(), vec![music.clone()], "music root applies from disk");

        let raw = std::fs::read_to_string(home.join(".luno_config.json")).expect("config file");
        let persisted: serde_json::Value = serde_json::from_str(&raw).expect("config json");
        assert_eq!(persisted["volume"].as_f64(), Some(0.42), "volume persisted: {raw}");
        assert_eq!(persisted["auto_discovery"].as_bool(), Some(true));
        assert_eq!(persisted["global_keys"].as_bool(), Some(false));
        assert_eq!(persisted["video_mode"].as_bool(), Some(true));
        assert_eq!(persisted["youtube_cookies_browser"].as_str(), Some("firefox"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn scan_with_all_roots_unreadable_preserves_library() {
        use crate::library::scanner::{RootStatus as ScanRootStatus, ScanError, ScanOutcome};
        use std::collections::BTreeMap;
        use std::sync::Mutex;

        let state = AppState::new(1);
        // Seed a non-empty library the way a successful scan would.
        let mut playlists = BTreeMap::new();
        playlists.insert(
            "Unsorted".to_string(),
            vec![PathBuf::from("/music/Fixture Artist - Fixture Song 1.m4a")],
        );
        state.replace_library(Generation(1), playlists);
        assert_eq!(state.library().tracks.len(), 1);

        let delivered: StdArc<Mutex<Vec<String>>> = StdArc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        state.set_event_sink(StdArc::new(move |event| {
            if matches!(event.event, Event::Error { .. }) {
                sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{event:?}"));
            }
            Ok(())
        }));
        state.start_event_delivery_pump();

        // Every root unreadable -> the previous library must survive and an
        // explanatory error must be published instead of an empty snapshot.
        let generation = state
            .scan_async_with(|_, token| ScanOutcome {
                playlists: BTreeMap::new(),
                roots: vec![(PathBuf::from("/gone"), ScanRootStatus::Missing)],
                errors: Vec::<ScanError>::new(),
            })
            .expect("scan accepted");
        let _ = generation;
        for _ in 0..100 {
            if !delivered.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            state.library().tracks.len(),
            1,
            "library must not be wiped when all roots are unreadable"
        );
        assert!(
            delivered
                .lock()
                .unwrap()
                .iter()
                .any(|message| message.contains("keeping previous library")),
            "expected a 'keeping previous library' error event"
        );
    }

    #[test]
    fn migration_status_is_sanitized_diagnostic_data() {
        let status = MigrationStatus::Completed {
            warnings: 1,
            snapshot_created: true,
            removed_previews: 2,
        };
        let json = serde_json::to_string(&status).unwrap();
        assert!(json.contains("snapshot_created"));
        assert!(!json.contains("/"));
    }

    fn unique_home(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("luno-{label}-{}-{nonce}", std::process::id()))
    }

    fn default_envelope() -> CommandEnvelope {
        CommandEnvelope { version: 1, request_id: "boot-test".into(), command: Command::GetLibrary }
    }

    #[test]
    fn load_settings_resolves_relative_music_root_against_home() {
        let home = unique_home("relroot");
        let music = home.join("Music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(home.join(".luno_config.json"), r#"{"music_root":"Music"}"#).unwrap();
        let state = AppState::new(1);
        let mut envelope = default_envelope();
        envelope.command = Command::LoadSettings { home: home.to_string_lossy().into_owned() };
        let value = state.dispatch(envelope.into()).expect("relative root should resolve");
        let expected = music.display().to_string();
        assert_eq!(value.get("music_root").and_then(serde_json::Value::as_str), Some(expected.as_str()));
        assert_eq!(state.scan_roots(), vec![music]);
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn load_settings_rejects_missing_relative_music_root() {
        let home = unique_home("relroot-missing");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".luno_config.json"), r#"{"music_root":"MissingFolder"}"#).unwrap();
        let state = AppState::new(1);
        let mut envelope = default_envelope();
        envelope.command = Command::LoadSettings { home: home.to_string_lossy().into_owned() };
        let error = state.dispatch(envelope.into()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        std::fs::remove_dir_all(&home).ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn load_settings_seeds_persisted_volume_into_engine_state() {
        let home = unique_home("volseed");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".luno_config.json"), r#"{"volume":0.35}"#).unwrap();
        let state = AppState::new(1);
        let mut envelope = default_envelope();
        envelope.command = Command::LoadSettings { home: home.to_string_lossy().into_owned() };
        let value = state.dispatch(envelope.into()).expect("persisted volume should load");
        assert_eq!(value.get("volume").and_then(serde_json::Value::as_f64), Some(0.35));
        let stored = f32::from_bits(state.volume.load(Ordering::Acquire));
        assert!(
            (stored - 0.35).abs() < 1e-6,
            "persisted volume must seed the engine so the first track plays at the saved level, got {stored}"
        );
        std::fs::remove_dir_all(&home).ok();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn slow_search_does_not_delay_pause_or_job_cancellation() {
        use std::os::unix::fs::PermissionsExt;
        let root = unique_home("responsive-search-controls");
        std::fs::create_dir_all(&root).unwrap();
        let helper = root.join("helper");
        let ytdlp = root.join("yt-dlp");
        let started = root.join("started");
        let release = root.join("release");
        std::fs::write(&helper, "fixture").unwrap();
        std::fs::write(&ytdlp, format!("#!/bin/sh\ntouch \"{}\"\nwhile [ ! -f \"{}\" ]; do /bin/sleep 0.01; done\nprintf '%s\\n' '{{\"entries\":[]}}'\n", started.display(), release.display())).unwrap();
        std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 4);
        state.set_bundle_helper(Some(helper));
        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(Path::new("fixture.wav")).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap() = Box::new(backend);
        *state.playback_status.lock().unwrap() = crate::contracts::types::PlaybackStatus::Playing;
        let (token_tx, token_rx) = std::sync::mpsc::channel();
        state.submit(state.generation("cancellable-fixture", Generation(1)), move |token| {
            token_tx.send(token.clone()).unwrap();
            while !token.is_cancelled() { std::thread::sleep(Duration::from_millis(1)); }
        }).unwrap();
        let token = token_rx.recv().unwrap();
        let search_state = state.clone();
        let search = std::thread::spawn(move || search_state.dispatch(CommandEnvelope {
            version: 1, request_id: "slow-search".into(),
            command: Command::SearchDownloader { query: "https://www.youtube.com/playlist?list=fixture".into(), try_soundcloud: false, limit: 10 },
        }));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !started.exists() && std::time::Instant::now() < deadline { std::thread::sleep(Duration::from_millis(1)); }
        let helper_started = started.exists();
        let control_state = state.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let controls = std::thread::spawn(move || {
            let pause = control_state.dispatch(CommandEnvelope { version: 1, request_id: "responsive-pause".into(), command: Command::Pause });
            let cancel = control_state.dispatch(CommandEnvelope { version: 1, request_id: "responsive-cancel".into(), command: Command::CancelJob { job_id: JobId("cancellable-fixture".into()) } });
            done_tx.send((pause, cancel)).unwrap();
        });
        let result = done_rx.recv_timeout(Duration::from_millis(250));
        // Always release the fixture before assertions, including the failing baseline.
        std::fs::write(release, "release").unwrap();
        let _lookup = search.join().unwrap();
        controls.join().unwrap();
        assert!(helper_started, "the slow lookup must be in flight before exercising controls");
        let (pause, cancel) = result.expect("provider lookup must not delay Pause or CancelJob");
        pause.unwrap(); cancel.unwrap();
        assert!(!probe.snapshot().4);
        assert!(token.is_cancelled());
        state.shutdown_events(crate::contracts::events::ShutdownReason::System, Duration::from_secs(1));
        for command in [Command::Pause, Command::Resume, Command::CancelJob { job_id: JobId("cancellable-fixture".into()) }] {
            let error = state.dispatch(CommandEnvelope { version: 1, request_id: "late-control".into(), command }).unwrap_err();
            assert_eq!(error.code, ErrorCode::ShuttingDown);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn repeated_pause_requests_never_resume_or_hold_audio_during_publication() {
        let state = AppState::with_preview_store(
            PreviewAssetStore::at(unique_home("pause-publication")).unwrap(), 4,
        );
        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(Path::new("fixture.wav")).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap() = Box::new(backend);
        *state.playback_status.lock().unwrap() = crate::contracts::types::PlaybackStatus::Playing;

        // A slow consumer/publication must not occupy the audio device mutex.
        let video = state.video_current.lock().unwrap();
        let worker_state = state.clone();
        let worker = std::thread::spawn(move || worker_state.pause_track());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while probe.snapshot().4 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!probe.snapshot().4, "pause must reach output before video publication");
        let audio_available = state.audio.try_lock().is_ok();
        drop(video);
        worker.join().unwrap().unwrap();
        assert!(audio_available, "pause must release audio before waiting for video/OS publication");

        for _ in 0..5 { state.pause_track().unwrap(); }
        assert!(!probe.snapshot().4, "queued pause clicks must never toggle output back on");
        assert_eq!(*state.playback_status.lock().unwrap(), crate::contracts::types::PlaybackStatus::Paused);
        state.resume_track().unwrap();
        assert!(probe.snapshot().4, "explicit resume still starts output");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mute_does_not_wait_for_a_busy_audio_backend() {
        let state = AppState::with_preview_store(
            PreviewAssetStore::at(std::env::temp_dir().join(format!("luno-volume-lock-{}", std::process::id()))).unwrap(),
            4,
        );
        let held = state.audio.lock().unwrap();
        let worker_state = state.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            worker_state.set_volume(0.0).unwrap();
            done_tx.send(()).unwrap();
        });
        done_rx.recv_timeout(Duration::from_millis(250)).expect("mute should bypass the backend lock");
        assert_eq!(f32::from_bits(state.volume.load(Ordering::Acquire)), 0.0);
        drop(held);
        worker.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn recommendation_tap_and_discover_toggle_do_not_wait_for_preview_helper() {
        use std::os::unix::fs::PermissionsExt;

        let root = unique_home("responsive-preview");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let helper = root.join("helper");
        let started = root.join("helper-started");
        std::fs::write(&helper, format!("#!/bin/sh\nprintf started > '{}'\nsleep 30\n", started.display())).unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 8);
        state.set_preview_toolchain(Some(helper), Some(PathBuf::from("/usr/bin/false")));
        let physical = TrackId::new("physical-seed").unwrap();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(vec![physical], 0);
        let seeds = vec![PreviewSeed { artist: "Fixture Artist".into(), title: "Fixture Song".into() }];
        let key = AppState::preview_ids(&seeds).unwrap().remove(0);
        *state.preview_seeds.lock().unwrap_or_else(|e| e.into_inner()) = seeds.clone();
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) =
            PreviewSession::start_prefetch(1, vec![TrackId::new("physical-seed").unwrap()], 0, vec![key.clone()]);
        state.ensure_prepared(1, &key);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !started.is_file() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(started.is_file(), "fixture helper did not start");

        let tapped_at = std::time::Instant::now();
        state.preview_tap(&seeds, &key.0).expect("tap should be admitted");
        assert!(tapped_at.elapsed() < Duration::from_secs(1), "tap waited for the helper");
        let toggled_at = std::time::Instant::now();
        state.discover_enable(&seeds).expect("Discover should enable");
        state.discover_disable().expect("Discover should disable");
        assert!(toggled_at.elapsed() < Duration::from_secs(1), "Discovery toggle waited for the helper");
        state.cancel_preview_tasks();
        let report = state.tasks.shutdown(Duration::from_secs(3));
        assert!(!report.timed_out, "preview helper did not stop after cancellation");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_runtime_home_returns_the_home_or_reports_unavailable() {
        let state = AppState::new(1);
        let mut envelope = default_envelope();
        envelope.command = Command::ResolveRuntimeHome;
        match state.dispatch(envelope.into()) {
            Ok(value) => {
                let home = value.get("home").and_then(serde_json::Value::as_str).unwrap();
                assert_eq!(home, std::env::var_os("HOME").unwrap().to_string_lossy());
            }
            Err(error) => assert_eq!(error.code, ErrorCode::InvalidRequest),
        }
    }

    #[test]
    fn load_settings_rejects_non_directory_home() {
        let home = unique_home("relroot-file");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".luno_config.json"), r#"{"music_root":"Music"}"#).unwrap();
        let state = AppState::new(1);
        for envelope in [
            CommandEnvelope { version: 1, request_id: "boot-file".into(), command: Command::LoadSettings { home: home.join(".luno_config.json").to_string_lossy().into_owned() } },
            CommandEnvelope { version: 1, request_id: "boot-relative".into(), command: Command::LoadSettings { home: "relative-home".into() } },
        ] {
            let error = state.dispatch(envelope).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidRequest);
        }
        std::fs::remove_dir_all(&home).ok();
    }

    fn fixture_helper(home: &Path, name: &str, body: &str) -> PathBuf {
        let path = home.join(name);
        std::fs::write(&path, body).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o755);
        }
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[test]
    fn start_download_creates_missing_destination_inside_root_and_passes_source() {
        let root = unique_home("dl-create");
        std::fs::create_dir_all(&root).unwrap();
        let helper = fixture_helper(
            &root,
            "capture-helper.sh",
            &format!(
                "#!/bin/sh\nprintf 'ID3\\003\\000\\000\\000' > \"$1\"\nprintf '%s' \"${{2:-none}}\" > '{}'\nprintf '%s' \"$HOME\" > '{}'\n",
                root.join("captured.source").display(),
                root.join("captured.home").display(),
            ),
        );
        let state = AppState::new(2);
        state.set_scan_roots(vec![root.clone()]);
        let destination = root.join("Unsorted").join("job-1.mp3");
        let mut envelope = default_envelope();
        envelope.request_id = "dl-create".into();
        envelope.command = Command::StartDownload {
            job_id: JobId("job-1".into()),
            destination: destination.to_string_lossy().into_owned(),
            helper: helper.to_string_lossy().into_owned(),
            source: "scsearch1:fixture query".into(),
        };
        assert!(state.dispatch(envelope.into()).is_ok());
        assert!(root.join("Unsorted").is_dir());
        let mut succeeded = false;
        for _ in 0..300 {
            if state.events().iter().any(|envelope| matches!(&envelope.event, Event::JobUpdated { job } if job.id.0 == "job-1" && job.state == crate::contracts::types::JobState::Succeeded)) {
                succeeded = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(succeeded);
        assert!(destination.exists());
        let captured = std::fs::read_to_string(root.join("captured.source")).unwrap();
        assert_eq!(captured, "scsearch1:fixture query");
        let captured_home = std::fs::read_to_string(root.join("captured.home")).unwrap();
        assert!(!Path::new(&captured_home).starts_with(&root));
        assert!(!Path::new(&captured_home).exists(), "per-job helper home should be cleaned after completion");
        let retry = state.dispatch(default_envelope_retry("job-1")).unwrap();
        assert!(retry.get("job_id").is_some());
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn playlist_preview_returns_complete_missing_destination_items_and_metadata() {
        let root = unique_home("playlist-preview-complete");
        let target = root.join("Target");
        let elsewhere = root.join("Other");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(target.join("Artist - Song 0.m4a"), b"ID3present").unwrap();
        std::fs::write(elsewhere.join("Artist - Song 1.m4a"), b"ID3other").unwrap();
        std::fs::write(target.join(".downloaded_vids"), "video-2\n").unwrap();
        let mut review = crate::download::sync::PlaylistSyncReviewState::default();
        review.dismiss("video-3").unwrap(); review.save(&target).unwrap();
        let mut entries: Vec<_> = (0..61).map(|index| serde_json::json!({"id":format!("video-{index}"), "title":format!("Artist - Song {index}"), "playlist_title":"My complete list"})).collect();
        entries.push(serde_json::json!({"id":"private-video", "title":"[Private video]"}));
        let data = root.join("listing.json");
        std::fs::write(&data, serde_json::json!({"title":"My complete list", "entries":entries}).to_string()).unwrap();
        let helper = fixture_helper(&root, "helper", "#!/bin/sh\nexit 0\n");
        fixture_helper(&root, "yt-dlp", &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat '{}'\n", root.join("args").display(), data.display()));
        let state = AppState::with_preview_store(PreviewAssetStore::at(root.join("previews")).unwrap(), 4);
        state.set_scan_roots(vec![root.clone()]); state.set_bundle_helper(Some(helper));
        let result = state.dispatch(CommandEnvelope { version:1, request_id:"playlist-preview".into(), command:Command::PreviewDownloadPlaylist { url:"https://www.youtube.com/watch?v=video-0&list=PLfixture".into(), destination:target.to_string_lossy().into_owned() } }).unwrap();
        let preview: crate::contracts::types::PlaylistDownloadPreview = serde_json::from_value(result).unwrap();
        assert_eq!(preview.url, "https://www.youtube.com/playlist?list=PLfixture");
        assert_eq!(preview.title, "My complete list");
        assert_eq!((preview.total, preview.downloaded, preview.unavailable, preview.skipped, preview.items.len()), (62, 1, 1, 1, 59));
        assert!(preview.items.iter().any(|item| item.title == "Song 1"), "audio elsewhere is still missing from the selected playlist");
        assert!(preview.items.iter().any(|item| item.title == "Song 2"), "stale success markers cannot hide deleted physical files");
        let args = std::fs::read_to_string(root.join("args")).unwrap();
        assert!(args.contains("--yes-playlist")); assert!(!args.contains("--playlist-items"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn download_error_messages_classify_causes_without_echoing_diagnostics() {
        for (diagnostic, expected) in [
            ("ERROR: Private video: sign in https://video.test/watch?token=secret", "account access"),
            ("WARNING /Users/person/token | ERROR: Requested format is not available", "audio format"),
            ("ERROR: HTTP Error 429: Too Many Requests https://secret.test", "HTTP 429"),
            ("ERROR: /Users/person/file: No space left on device", "disk is full"),
            ("ERROR: token=super-secret unknown error C:\\Users\\person", "download failed"),
        ] {
            let message = sanitize_download_error(diagnostic);
            assert!(message.contains(expected), "{message}");
            for private in ["secret", "person", "https://", "C:"] { assert!(!message.contains(private), "{message}"); }
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_downloads_publish_actionable_job_scoped_errors_without_private_details() {
        let root = unique_home("download-failure-reasons");
        std::fs::create_dir_all(&root).unwrap();
        for (job_name, body, existing, expected) in [
            ("helper-denied", "#!/bin/sh\nprintf '%s\\n' 'WARNING: config /Users/private-person/.config/secret' 'ERROR: unable to download video data: HTTP Error 403: Forbidden https://provider.test/media?token=private-secret' >&2\nexit 1\n", false, "HTTP 403"),
            ("duplicate", "#!/bin/sh\nprintf 'ID3\\003\\000\\000\\000' > \"$1\"\n", true, "already exists"),
        ] {
            let state = AppState::with_preview_store(PreviewAssetStore::at(root.join(format!("previews-{job_name}"))).unwrap(), 4);
            state.set_scan_roots(vec![root.clone()]);
            let helper = fixture_helper(&root, &format!("{job_name}.sh"), body);
            let destination = root.join(format!("{job_name}.m4a"));
            if existing { std::fs::write(&destination, b"ID3original audio").unwrap(); }
            state.start_download(JobId(job_name.into()), destination.clone(), helper, "https://example.test/video".into()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let error = loop {
                let found = state.events().iter().find_map(|envelope| match &envelope.event {
                    Event::Error { error } => Some((envelope.job_id.clone(), error.message.clone())),
                    _ => None,
                });
                if let Some(error) = found { break error; }
                assert!(std::time::Instant::now() < deadline, "download should reach a terminal error");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!(error.1.contains(expected), "actionable failure missing: {}", error.1);
            assert_eq!(error.0, Some(JobId(job_name.into())), "normal download errors must identify their job");
            for private in ["private-person", "private-secret", "provider.test", root.to_str().unwrap()] {
                assert!(!error.1.contains(private), "published errors must not expose local paths or signed URLs");
            }
            if existing { assert_eq!(std::fs::read(destination).unwrap(), b"ID3original audio"); }
            state.shutdown(Duration::from_secs(1));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    fn default_envelope_retry(job_id: &str) -> CommandEnvelope {
        CommandEnvelope { version: 1, request_id: "dl-retry".into(), command: Command::RetryDownload { job_id: JobId(job_id.into()) } }
    }

    #[test]
    fn start_download_rejects_missing_parent_outside_root() {
        let root = unique_home("dl-escape");
        std::fs::create_dir_all(&root).unwrap();
        let helper = fixture_helper(&root, "simple-helper.sh", "#!/bin/sh\nprintf 'ID3' > \"$1\"\n");
        let state = AppState::new(2);
        state.set_scan_roots(vec![root.clone()]);
        let escape = std::env::temp_dir().join(format!("luno-escape-{}", std::process::id())).join("job.mp3");
        let mut envelope = default_envelope();
        envelope.request_id = "dl-escape".into();
        envelope.command = Command::StartDownload {
            job_id: JobId("job-escape".into()),
            destination: escape.to_string_lossy().into_owned(),
            helper: helper.to_string_lossy().into_owned(),
            source: "https://example.test/a".into(),
        };
        let error = state.dispatch(envelope.into()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bundle_helper_path_reports_configured_helper_or_unavailable() {
        let state = AppState::new(1);
        let mut envelope = default_envelope();
        envelope.command = Command::BundleHelperPath;
        let error = state.dispatch(envelope.into()).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        let home = unique_home("bundle-helper");
        std::fs::create_dir_all(&home).unwrap();
        let helper = fixture_helper(&home, "luno-download-helper", "#!/bin/sh\nexit 0\n");
        state.set_bundle_helper(Some(helper.clone()));
        let mut envelope = default_envelope();
        envelope.command = Command::BundleHelperPath;
        let value = state.dispatch(envelope.into()).unwrap();
        assert_eq!(value.get("helper").and_then(serde_json::Value::as_str), Some(helper.to_string_lossy().as_ref()));
        std::fs::remove_dir_all(&home).ok();
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn playback_commands_report_explicit_backend_unavailability() {
        let state = AppState::new(1);
        let error = state
            .dispatch(CommandEnvelope {
                version: 1,
                request_id: "play-test".into(),
                command: Command::Play {
                    track_id: TrackId("track".into()),
                },
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.retryable);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn playback_commands_report_missing_track_and_unloaded_state() {
        let state = AppState::new(1);
        let play = state
            .dispatch(CommandEnvelope {
                version: 1,
                request_id: "play-missing".into(),
                command: Command::Play {
                    track_id: TrackId("missing".into()),
                },
            })
            .unwrap_err();
        assert_eq!(play.code, ErrorCode::NotFound);
        let pause = state
            .dispatch(CommandEnvelope {
                version: 1,
                request_id: "pause-empty".into(),
                command: Command::Pause,
            })
            .unwrap_err();
        assert_eq!(pause.code, ErrorCode::NotFound);
    }

    #[test]
    fn provider_metadata_is_used_by_scan_publication_path() {
        let state = AppState::new(1);
        let path = PathBuf::from("/music/song.mp3");
        state.set_provider_metadata(
            path.clone(),
            TrackMetadata {
                title: "Provider title".into(),
                artist: "Provider artist".into(),
                duration_ms: 1234,
                provider: Some(crate::domain::identity::ProviderIdentity {
                    provider: "youtube".into(),
                    id: "abc".into(),
                }),
            },
        );

        let snapshot = state.replace_library(
            Generation(1),
            BTreeMap::from([(String::from("Unsorted"), vec![path])]),
        );

        assert_eq!(snapshot.tracks[0].title, "Provider title");
        assert_eq!(
            snapshot.tracks[0]
                .provider
                .as_ref()
                .map(|provider| provider.id.as_str()),
            Some("abc")
        );
    }

    #[test]
    fn same_stem_files_in_different_folders_get_distinct_track_ids() {
        let state = AppState::new(1);
        // No " - " separator and no tags: both files derive the identical
        // metadata id. They must still stay distinct, playable tracks.
        let unsorted = PathBuf::from("/music/Unsorted/song.m4a");
        let favorites = PathBuf::from("/music/Favorites/song.m4a");

        let snapshot = state.replace_library(
            Generation(1),
            BTreeMap::from([
                (String::from("Unsorted"), vec![unsorted.clone()]),
                (String::from("Favorites"), vec![favorites.clone()]),
            ]),
        );

        assert_eq!(snapshot.tracks.len(), 2);
        let ids: Vec<_> = snapshot.tracks.iter().map(|track| track.id.0.clone()).collect();
        assert_ne!(ids[0], ids[1], "colliding metadata ids must be discriminated");
        assert!(ids.iter().all(|id| id.starts_with("metadata:")));
        for track in &snapshot.tracks {
            assert_eq!(track.artist, None);
            let resolved = state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).get(&track.id).cloned();
            assert_eq!(resolved.is_some(), true);
        }
        // Each id resolves to its OWN file.
        let first = state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).get(&snapshot.tracks[0].id).cloned().unwrap();
        let second = state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).get(&snapshot.tracks[1].id).cloned().unwrap();
        assert_ne!(first, second);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn recommendation_prefetch_cannot_restore_an_old_queue_over_shuffle() {
        let root = unique_home("shuffle-prefetch-policy");
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::new(16);
        let original: Vec<_> = (0..12).map(|i| TrackId::new(format!("physical-{i}")).unwrap()).collect();
        for id in &original {
            let path = root.join(format!("{}.m4a", id.0));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap().insert(id.clone(), path);
        }
        let probe = PlaybackProbe::default();
        *state.audio.lock().unwrap() = Box::new(probe.clone());
        state.play_with_context_from(original[5].clone(), original.clone(), None).unwrap();
        wait_for_current_track(&state, &original[5]);
        let recommendation = TrackId::new("recommendation").unwrap();
        *state.preview_session.lock().unwrap() = PreviewSession::start_prefetch(
            100, original.clone(), 5, vec![recommendation.clone()],
        );
        assert!(state.preview_step(true).is_err(), "prefetch cannot accept focused transport commands");
        assert_eq!(state.playback.lock().unwrap().queue(), original);
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "shuffle-on".into(), command: Command::ToggleShuffle,
        }).unwrap();
        let shuffled = state.playback.lock().unwrap().queue().to_vec();
        assert_ne!(shuffled, original);
        for index in [1, 2] {
            state.dispatch(CommandEnvelope {
                version: CONTRACT_VERSION, request_id: format!("next-{index}").into(), command: Command::Next,
            }).unwrap();
            wait_for_current_track(&state, &shuffled[index]);
            assert_eq!(state.playback.lock().unwrap().queue(), shuffled, "prefetch is not a queue owner");
            // Simulate the next recommendation window arriving during playback.
            *state.preview_session.lock().unwrap() = PreviewSession::start_prefetch(
                100 + index as u64, original.clone(), 5, vec![recommendation.clone()],
            );
        }
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "previous".into(), command: Command::Previous,
        }).unwrap();
        wait_for_current_track(&state, &shuffled[1]);
        assert_eq!(state.playback.lock().unwrap().queue(), shuffled);

        let audio_before_cancel = probe.snapshot();
        *state.preview_session.lock().unwrap() = PreviewSession::start_prefetch(
            150, original.clone(), 5, vec![recommendation.clone()],
        );
        state.preview_cancel().unwrap();
        assert_eq!(state.playback.lock().unwrap().queue(), shuffled);
        assert_eq!(probe.snapshot(), audio_before_cancel, "cancelling prefetch must not reload audio");

        // A focused preview may restore the shuffled traversal, but cannot
        // redefine the original order used when shuffle is switched off.
        *state.preview_session.lock().unwrap() = PreviewSession::start(
            200, shuffled.clone(), 1, vec![recommendation.clone()], &recommendation,
        );
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "focused-next".into(), command: Command::Next,
        }).unwrap();
        wait_for_current_track(&state, &shuffled[2]);
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "shuffle-off".into(), command: Command::ToggleShuffle,
        }).unwrap();
        assert_eq!(state.playback.lock().unwrap().queue(), original);
        assert_eq!(state.playback.lock().unwrap().current(), Some(&shuffled[2]));
        state.tasks.cancel_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn toggling_shuffle_publishes_the_current_audio_position() {
        let state = AppState::new(8);
        let current = TrackId::new("shuffle-position-current").unwrap();
        let context = vec![current.clone(), TrackId::new("shuffle-position-next").unwrap()];
        state.playback.lock().unwrap().replace(context, 0);
        *state.current_track.lock().unwrap() = Some(current);
        *state.playback_status.lock().unwrap() = crate::contracts::types::PlaybackStatus::Playing;
        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(Path::new("fixture.wav")).unwrap();
        backend.seek(Duration::from_secs(4)).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap() = Box::new(backend);

        for request_id in ["shuffle-position-on", "shuffle-position-off"] {
            state.dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: request_id.into(),
                command: Command::ToggleShuffle,
            }).unwrap();
        }
        let positions = std::cell::RefCell::new(Vec::new());
        state.drain_events(|envelope| {
            if let Event::PlaybackSnapshot { snapshot } = &envelope.event {
                positions.borrow_mut().push(snapshot.position_ms);
            }
            Ok(())
        }).unwrap();
        assert_eq!(positions.borrow().as_slice(), &[4_000, 4_000], "queue-only shuffle snapshots must preserve the audio cursor in both directions");
    }

    #[test]
    fn disabling_shuffle_during_discovery_updates_only_physical_order() {
        let state = AppState::new(8);
        let original: Vec<_> = (0..12).map(|i| TrackId::new(format!("physical-{i}")).unwrap()).collect();
        let shuffled = {
            let mut queue = state.playback.lock().unwrap();
            queue.play_with_context(original[5].clone(), original.clone());
            queue.toggle_shuffle();
            queue.queue().to_vec()
        };
        let recommendation = TrackId::new("recommendation").unwrap();
        let mut mode = DiscoverMode::new_anchored(100, shuffled, 0, vec![recommendation.clone()], Some(&recommendation), None).unwrap();
        mode.enable();
        let (projected, index) = mode.projected();
        state.playback.lock().unwrap().project(projected, index);
        *state.current_track.lock().unwrap() = Some(recommendation.clone());
        *state.discover.lock().unwrap() = Some(mode);
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "shuffle-off-discover".into(), command: Command::ToggleShuffle,
        }).unwrap();
        assert!(!state.playback.lock().unwrap().shuffle());
        assert_eq!(state.playback.lock().unwrap().current(), Some(&recommendation));
        assert!(state.discover.lock().unwrap().as_ref().unwrap().is_active());
        state.discover_disable().unwrap();
        assert_eq!(state.playback.lock().unwrap().queue(), original);
        assert_eq!(state.playback.lock().unwrap().current(), Some(&original[5]));
    }

    /// RED repro (2026-08-25): "skipped ahead with Shuffle on, then couldn't
    /// go back a couple songs." next/previous used to re-enter
    /// play_with_context, which under shuffle RE-SHUFFLED the whole queue
    /// current-first — so the first Previous landed at index 0 and every
    /// further press was stuck, while the shuffle order mutated on each skip.
    /// Skips must walk the EXISTING shuffled order without rebuilding it.
    #[cfg(target_os = "macos")]
    #[test]
    fn previous_walks_back_through_shuffled_queue_without_rebuilding_it() {
        let state = AppState::new(8);
        // MUTE THE TEST HARNESS: this test loads REAL decodable audio through
        // the REAL backend, which would otherwise blast tones through the
        // machine's speakers at the seeded volume while `cargo test` runs.
        // Zero volume keeps the full production path intact and silent.
        state.volume.store(0.0f32.to_bits(), Ordering::Release);
        let dir = std::env::temp_dir().join(format!("luno-shuffle-back-{}", std::process::id()));
        let playlist_dir = dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        // REAL decodable PCM WAVs: undecodable fixtures would trip the
        // failure-recovery auto-skip and race the index assertions.
        let mut paths = Vec::new();
        for name in ["Artist - Song A.wav", "Artist - Song B.wav", "Artist - Song C.wav", "Artist - Song D.wav", "Artist - Song E.wav"] {
            paths.push(write_wav_fixture(&playlist_dir.join(name)));
        }
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), paths)]));
        let queue: Vec<TrackId> = snapshot.tracks.iter().map(|t| t.id.clone()).collect();
        let wait_for_selected_track = || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                let selected = state.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
                let started = state.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if selected.is_some() && selected == started { return; }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        // Play the third track with shuffle OFF so the physical order is known.
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "play".into(),
            command: Command::PlayWithContext { track_id: queue[2].clone(), context: queue.clone() },
        }).expect("initial play");
        wait_for_selected_track();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current_index(), Some(2));
        // Shuffle ON: current-first, rest randomized. Capture the order.
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).toggle_shuffle();
        let shuffled = state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue().to_vec();
        assert_eq!(shuffled[0], queue[2], "current stays first");
        // Skip ahead twice (as the user did).
        for i in 0..2 {
            state.dispatch(CommandEnvelope {
                version: CONTRACT_VERSION, request_id: format!("next-{i}").into(),
                command: Command::Next,
            }).expect("next");
            wait_for_selected_track();
        }
        let after_skips = state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue().to_vec();
        assert_eq!(after_skips, shuffled, "skips must NOT rebuild/re-shuffle the queue");
        let current_after_skips = state.playback.lock().unwrap_or_else(|e| e.into_inner()).current_index().unwrap();
        assert_eq!(current_after_skips, 2, "started at 0, two Next presses");
        // Go BACK a couple songs — must walk the same list, one entry per press.
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "prev1".into(),
            command: Command::Previous,
        }).expect("previous #1");
        wait_for_selected_track();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current_index(), Some(1), "first Previous moves back one");
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION, request_id: "prev2".into(),
            command: Command::Previous,
        }).expect("previous #2");
        wait_for_selected_track();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current_index(), Some(0), "second Previous moves back again");
        assert_eq!(*state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue(), shuffled, "queue still untouched after going back");
        // And toggling shuffle OFF restores the TRUE original playlist order.
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).toggle_shuffle();
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue(), &queue);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The ToggleShuffle command must publish its OWN snapshot carrying the new
    /// flag, not merely mutate queue memory that some later heartbeat or
    /// transport event happens to ship: the native shell mirrors `shuffle` from
    /// the snapshot stream, so a flag that only arrived on the next tick would
    /// leave the button looking dead after a press. Repeat is published the
    /// same way, and neither publication re-sends an unchanged queue.
    #[test]
    fn toggling_shuffle_publishes_its_own_flag_bearing_snapshot() {
        let state = AppState::new(8);
        let original: Vec<TrackId> = (0..12)
            .map(|index| TrackId::new(format!("metadata:shuffle-publish-{index}:0")).unwrap())
            .collect();
        state.playback.lock().unwrap_or_else(|e| e.into_inner()).replace(original.clone(), 4);
        let snapshots_since = |state: &AppState, seen: usize| -> Vec<crate::contracts::types::PlaybackSnapshot> {
            state
                .events()
                .into_iter()
                .skip(seen)
                .filter_map(|envelope| match envelope.event {
                    Event::PlaybackSnapshot { snapshot } => Some(snapshot),
                    _ => None,
                })
                .collect()
        };

        let seen = state.events().len();
        state
            .dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "shuffle-publish-on".into(),
                command: Command::ToggleShuffle,
            })
            .unwrap();
        let on = snapshots_since(&state, seen);
        assert_eq!(on.len(), 1, "the toggle itself must publish exactly one snapshot");
        assert!(on[0].shuffle, "the toggle's own snapshot must carry shuffle = true");
        assert_eq!(on[0].current_index, Some(0), "shuffle keeps the current track, now at the head");
        assert_eq!(
            on[0].queue.as_ref().and_then(|queue| queue.first()),
            Some(&original[4]),
            "the playing track stays first through the toggle"
        );
        let shuffled = on[0].queue.clone().expect("a changed queue is published");
        assert_eq!(shuffled.len(), original.len(), "shuffle is a permutation, not a filter");
        assert_ne!(shuffled, original, "the published order is genuinely shuffled");

        let seen = state.events().len();
        state
            .dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "shuffle-publish-off".into(),
                command: Command::ToggleShuffle,
            })
            .unwrap();
        let off = snapshots_since(&state, seen);
        assert_eq!(off.len(), 1, "turning shuffle off publishes its own snapshot");
        assert!(!off[0].shuffle, "the toggle's own snapshot must carry shuffle = false");
        assert_eq!(off[0].queue.as_deref(), Some(original.as_slice()), "turning shuffle off restores the physical order");
        assert_eq!(off[0].current_index, Some(4), "the playing track keeps its slot in the restored order");

        let seen = state.events().len();
        state
            .dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "shuffle-publish-repeat".into(),
                command: Command::SetRepeat { repeat: crate::contracts::events::RepeatMode::All },
            })
            .unwrap();
        let repeat = snapshots_since(&state, seen);
        assert_eq!(repeat.len(), 1, "SetRepeat publishes its own snapshot");
        assert_eq!(
            repeat[0].repeat,
            crate::contracts::events::RepeatMode::All,
            "repeat mode rides the snapshot like shuffle"
        );
        assert!(repeat[0].queue.is_none(), "an unchanged queue must stay off the wire");
    }

    /// RED repro (2026-08-25 evening, revised same day): the ORIGINAL bug was
    /// an UNCANCELLABLE `.lock()` per stage request — skip-storms + the 2 s
    /// song-page poll piled blocked threads into the 32-slot registry until
    /// playback starved. The first fix (defer-on-busy) over-corrected: a
    /// deferred current track had no guaranteed retrier and videos took
    /// minutes. FINAL CONTRACT: repeated requests for one track collapse to
    /// a SINGLE cancellable waiter (inflight dedupe); the waiter polls the
    /// store with cancel checkpoints and COMPLETES once it frees.
    #[test]
    fn stage_requests_never_pile_up_behind_a_busy_store() {
        let state = AppState::new(32);
        let video_root = std::env::temp_dir().join(format!("luno-video-pileup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&video_root);
        state.set_video_runtime(video_root.clone(), Some(PathBuf::from("/nonexistent/yt-dlp")), None);
        // Index-cached fixture so completion after the store frees needs NO
        // network (nonexistent yt-dlp proves it).
        let stager = crate::video::staging::VideoStage::at(&video_root, None).expect("stager");
        stager.record_index("artistsong", "abc123");
        let cached = stager.external_destination(crate::video::staging::Slot::Current, "abc123").unwrap();
        std::fs::write(&cached, b"fake mp4 bytes").unwrap();

        *state.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = true;
        let music_dir = std::env::temp_dir().join(format!("luno-video-pileup-lib-{}", std::process::id()));
        let playlist_dir = music_dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        let track_path = playlist_dir.join("Artist - Song.wav");
        write_wav_fixture(&track_path);
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();
        state.set_playing(id.clone(), vec![id.clone()]);

        // Hold the store exactly like a slow download would…
        let guard = state.video_stager.lock().unwrap_or_else(|e| e.into_inner());
        state.video_stage_track(id.clone()).expect("initial request should start its waiter");
        assert!(state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(&id), "the first request owns the inflight marker");
        // Fill the registry while the first request is waiting on the store.
        // Later song-page polls must coalesce with that live worker instead
        // of surfacing a false Busy failure.
        for i in 0..VIDEO_STAGE_PRESSURE_LIMIT {
            state.submit(crate::runtime::task_registry::TaskSpec::new(format!("pressure-{i}"), crate::contracts::types::Generation(i as u64 + 900), None), |_token| {
                while !_token.is_cancelled() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }).expect("pressure task submit");
        }
        let active_before_repeats = state.tasks.active_count();
        assert!(active_before_repeats >= VIDEO_STAGE_PRESSURE_LIMIT);
        // …then hammer it the way skip-storms + the 2 s poll do. EVERY
        // request must coalesce into the single waiting worker.
        for _ in 0..25 {
            state.video_stage_track(id.clone()).expect("busy store must not error");
        }
        let active_while_held = state.tasks.active_count();
        assert_eq!(active_while_held, active_before_repeats, "inflight requests must coalesce under task pressure");
        assert!(state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(&id), "the single waiter keeps its inflight marker");
        // Release the store: the waiter must proceed to Ready on its own —
        // no second kick, no poll required.
        drop(guard);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut terminal = String::from("timeout");
        while std::time::Instant::now() < deadline {
            for envelope in state.pending_events() {
                if let crate::contracts::events::Event::VideoState { state: video } = &envelope.event {
                    if video.track_id.as_ref() == Some(&id) { terminal = format!("{:?}", video.status); }
                }
            }
            if terminal.contains("Ready") || terminal.contains("Unavailable") { break; }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(terminal.contains("Ready"), "waiter must complete once the store frees, got {terminal}");
        let shutdown = state.tasks.shutdown(std::time::Duration::from_secs(1));
        assert!(!shutdown.timed_out, "pressure tasks should stop cleanly");
        let _ = std::fs::remove_dir_all(&video_root);
        let _ = std::fs::remove_dir_all(&music_dir);
    }

    /// Mode intent survives pressure even though the stage request itself
    /// must defer, allowing the song page's retry loop to run after capacity
    /// returns.
    #[test]
    fn mode_enable_survives_stage_admission_pressure() {
        let state = AppState::new(32);
        let video_root = std::env::temp_dir().join(format!("luno-video-pressure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&video_root);
        state.set_video_runtime(video_root.clone(), Some(PathBuf::from("/nonexistent/yt-dlp")), None);
        let music_dir = std::env::temp_dir().join(format!("luno-video-pressure-lib-{}", std::process::id()));
        let playlist_dir = music_dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        let track_path = playlist_dir.join("Artist - Song.wav");
        write_wav_fixture(&track_path);
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();
        state.set_playing(id.clone(), vec![id.clone()]);

        // Saturate the registry with sleeping dummies.
        for i in 0..VIDEO_STAGE_PRESSURE_LIMIT {
            state.submit(crate::runtime::task_registry::TaskSpec::new(format!("dummy-{i}"), crate::contracts::types::Generation(i as u64 + 500), None), |_token| {
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }).expect("dummy submit");
        }
        assert!(state.tasks.active_count() >= VIDEO_STAGE_PRESSURE_LIMIT);
        state.set_video_mode(true).expect("busy stage admission must not reject the mode toggle");
        assert!(state.video_mode_enabled());
        let before = state.tasks.active_count();

        let error = state.video_stage_track(id.clone()).expect_err("pressure must be reported as retryable busy");
        assert_eq!(error.code, ErrorCode::Busy);
        assert!(error.retryable);
        assert_eq!(state.tasks.active_count(), before, "staging must not spawn under pressure");
        assert!(!state.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|video| {
            video.track_id.as_ref() == Some(&id)
                && matches!(video.status, crate::contracts::events::VideoStatus::Loading)
        }), "pressure rejection must not publish Loading without a worker");
        // Drains cleanly once dummies finish.
        std::thread::sleep(std::time::Duration::from_millis(1700));
        let _ = std::fs::remove_dir_all(&video_root);
        let _ = std::fs::remove_dir_all(&music_dir);
    }

    /// AUDIT (2026-08-25): the pipeline must plan CURRENT + exactly
    /// VIDEO_PREFETCH_DEPTH upcoming queue tracks, in order.
    #[test]
    fn prefetch_plan_covers_current_plus_depth_successors() {
        let id = |n: &str| TrackId::new(format!("metadata:t{n}:0")).unwrap();
        let queue: Vec<TrackId> = (0..10).map(|n| id(&n.to_string())).collect();
        // Current mid-queue: current first, then exactly depth successors.
        let plan = prefetch_plan(&queue, Some(2), VIDEO_PREFETCH_DEPTH);
        assert_eq!(plan.len(), 1 + VIDEO_PREFETCH_DEPTH);
        assert_eq!(plan[0], queue[2]);
        assert_eq!(plan[1], queue[3]);
        assert_eq!(plan[VIDEO_PREFETCH_DEPTH], queue[2 + VIDEO_PREFETCH_DEPTH]);
        // No current index: first `depth` entries.
        let plan = prefetch_plan(&queue, None, VIDEO_PREFETCH_DEPTH);
        assert_eq!(plan.len(), VIDEO_PREFETCH_DEPTH);
        assert_eq!(plan[0], queue[0]);
        // Queue shorter than depth: everything that exists.
        let short = vec![id("x")];
        let plan = prefetch_plan(&short, Some(0), VIDEO_PREFETCH_DEPTH);
        assert_eq!(plan, short);

        let recommendation = id("focused-rec");
        let focused = audible_video_plan(
            &queue,
            Some(2),
            Some(recommendation.clone()),
            true,
            VIDEO_PREFETCH_DEPTH,
        );
        assert_eq!(focused[0], recommendation);
        assert_eq!(&focused[1..], &queue[3..3 + VIDEO_PREFETCH_DEPTH]);
    }

    #[test]
    fn recommendation_video_plan_covers_the_temporary_window_after_audible_item() {
        let audible = TrackId::new("library-track").unwrap();
        let recommendations = (0..VIDEO_PREFETCH_DEPTH)
            .map(|index| TrackId::new(format!("recommendation-{index}")).unwrap())
            .collect::<Vec<_>>();
        let plan = recommendation_video_plan(Some(audible.clone()), &recommendations);
        assert_eq!(plan.first(), Some(&audible));
        assert_eq!(&plan[1..], recommendations.as_slice());

        // A recommendation that is also the audible identity must not be
        // staged twice when a mode handoff races the prefetch pass.
        let deduped = recommendation_video_plan(Some(recommendations[0].clone()), &recommendations);
        assert_eq!(deduped.len(), VIDEO_PREFETCH_DEPTH);

        // Preparing recommendations while song-page video mode is disabled
        // must not pull the unrelated audible library track as a side effect.
        assert_eq!(recommendation_video_plan(None, &recommendations), recommendations);
    }

    #[cfg(unix)]
    #[test]
    fn recommendation_video_prefetch_is_adopted_without_a_second_download() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("luno-recommendation-video-reuse-{}", std::process::id()));
        let video_root = root.join("videos");
        let library_root = root.join("library");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(library_root.join("Unsorted")).unwrap();
        let helper = root.join("video-helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\nif [ \"$1\" = \"--dump-json\" ]; then\n  printf '%s\\n' '{\"id\":\"rec-video\",\"title\":\"RecSong official video\",\"uploader\":\"RecArtist\",\"webpage_url\":\"https://www.youtube.com/watch?v=rec-video\"}'\n  exit 0\nfi\noutput=\"\"\nprevious=\"\"\nfor argument in \"$@\"; do\n  if [ \"$previous\" = \"output\" ]; then output=\"$argument\"; fi\n  if [ \"$argument\" = \"-o\" ]; then previous=\"output\"; else previous=\"\"; fi\ndone\nprintf 'synthetic mp4' > \"$output\"\n",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let state = AppState::with_preview_store(
            PreviewAssetStore::at(root.join("previews")).unwrap(),
            12,
        );
        state.set_video_runtime(video_root.clone(), Some(helper), None);
        let audio = library_root.join("Unsorted/Artist - Song.wav");
        write_wav_fixture(&audio);
        let library = state.replace_library(
            Generation(1),
            BTreeMap::from([(String::from("Unsorted"), vec![audio])]),
        );
        let audible = library.tracks[0].id.clone();
        state.set_playing(audible.clone(), vec![audible.clone()]);

        // Keep the audible item out of the helper path so this test isolates
        // recommendation scheduling and handoff reuse.
        let stager = crate::video::staging::VideoStage::at(&video_root, None).unwrap();
        stager.record_index("artistsong", "current-video");
        std::fs::write(
            stager.external_destination(crate::video::staging::Slot::Current, "current-video").unwrap(),
            b"synthetic current mp4",
        )
        .unwrap();

        let seed = PreviewSeed { artist: "RecArtist".into(), title: "RecSong".into() };
        let recommendation = AppState::preview_ids(std::slice::from_ref(&seed)).unwrap().remove(0);
        *state.preview_seeds.lock().unwrap_or_else(|e| e.into_inner()) = vec![seed];
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            PreviewSession::start_prefetch(7, vec![audible.clone()], 0, vec![recommendation.clone()]).unwrap(),
        );

        state.kick_video_pipeline();
        let stager = state.video_stager.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap();
        let next = stager.external_destination(crate::video::staging::Slot::Next, "rec-video").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while (!next.is_file() || stager.index_lookup("recartistrecsong", crate::video::staging::Slot::Next).is_none())
            && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(next.is_file(), "recommendation video prefetch did not publish its Next asset");
        assert!(stager.index_lookup("recartistrecsong", crate::video::staging::Slot::Next).is_some());

        // The click path must promote the prefetched Next file through the
        // indexed stage fast path. A missing index or file would invoke the
        // helper again and leave the recommendation loading.
        state.video_stage_track(recommendation.clone()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let ready = state.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|video| {
                video.track_id.as_ref() == Some(&recommendation)
                    && matches!(video.status, crate::contracts::events::VideoStatus::Ready)
            });
            if ready { break; }
            assert!(std::time::Instant::now() < deadline, "prepared recommendation did not adopt its video");
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(stager.external_destination(crate::video::staging::Slot::Current, "rec-video").unwrap().is_file());
        assert!(!next.is_file(), "adoption must move the prefetched Next asset into Current");
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn current_video_upgrade_runs_before_speculative_recommendation_download() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("luno-recommendation-video-priority-{}", std::process::id()));
        let video_root = root.join("videos");
        let library_root = root.join("library");
        let log = root.join("helper.log");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(library_root.join("Unsorted")).unwrap();
        let helper = root.join("video-helper");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\nlog={};\nif [ \"$1\" = \"--dump-json\" ]; then\n  case \"$*\" in\n    *Artist*Song*) id=current-video; title=\"Song official video\"; artist=Artist ;;\n    *) id=rec-video; title=\"RecSong official video\"; artist=RecArtist ;;\n  esac\n  printf '{{\"id\":\"%s\",\"title\":\"%s\",\"uploader\":\"%s\",\"webpage_url\":\"https://www.youtube.com/watch?v=%s\"}}\\n' \"$id\" \"$title\" \"$artist\" \"$id\"\n  exit 0\nfi\noutput=\"\"\nprevious=\"\"\nfor argument in \"$@\"; do\n  if [ \"$previous\" = \"output\" ]; then output=\"$argument\"; fi\n  if [ \"$argument\" = \"-o\" ]; then previous=output; else previous=\"\"; fi\ndone\nprintf 'download:%s\\n' \"$output\" >> \"$log\"\nprintf 'synthetic mp4' > \"$output\"\n",
                log.display()
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let state = AppState::with_preview_store(
            PreviewAssetStore::at(root.join("previews")).unwrap(),
            12,
        );
        state.set_video_runtime(video_root.clone(), Some(helper), None);
        let audio = library_root.join("Unsorted/Artist - Song.wav");
        write_wav_fixture(&audio);
        let library = state.replace_library(
            Generation(1),
            BTreeMap::from([(String::from("Unsorted"), vec![audio])]),
        );
        let audible = library.tracks[0].id.clone();
        state.set_playing(audible.clone(), vec![audible.clone()]);
        let seed = PreviewSeed { artist: "RecArtist".into(), title: "RecSong".into() };
        let recommendation = AppState::preview_ids(std::slice::from_ref(&seed)).unwrap().remove(0);
        *state.preview_seeds.lock().unwrap_or_else(|e| e.into_inner()) = vec![seed];
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            PreviewSession::start_prefetch(7, vec![audible.clone()], 0, vec![recommendation]).unwrap(),
        );
        *state.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = true;

        state.kick_video_pipeline();
        let rec_next = {
            let stager = state.video_stager.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap();
            stager.external_destination(crate::video::staging::Slot::Next, "rec-video").unwrap()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while (!rec_next.is_file() || !log.is_file()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(rec_next.is_file(), "recommendation download did not complete");
        let entries = std::fs::read_to_string(&log).unwrap_or_default();
        let upgrade = entries.find(".upgrading-current-current-video.mp4").expect("current high upgrade must run");
        let successor = entries.find("next-rec-video.mp4").expect("recommendation quick download must run");
        assert!(upgrade < successor, "successor video began before current upgrade: {entries}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn video_stages_a_recommendation_from_session_metadata() {
        let state = AppState::new(8);
        let video_root = std::env::temp_dir().join(format!("luno-video-recommendation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&video_root);
        state.set_video_runtime(video_root.clone(), Some(PathBuf::from("/nonexistent/yt-dlp")), None);
        let stager = crate::video::staging::VideoStage::at(&video_root, None).expect("stager");
        stager.record_index("artistsong", "abc123");
        let cached = stager.external_destination(crate::video::staging::Slot::Current, "abc123").unwrap();
        std::fs::write(&cached, b"fake mp4 bytes").unwrap();
        let seed = PreviewSeed { artist: "Artist".into(), title: "Song".into() };
        let id = AppState::preview_ids(std::slice::from_ref(&seed)).unwrap().remove(0);
        *state.preview_seeds.lock().unwrap_or_else(|e| e.into_inner()) = vec![seed];

        state.video_stage_track(id.clone()).expect("recommendation video request");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let ready = state.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|video| {
                video.track_id.as_ref() == Some(&id)
                    && matches!(video.status, crate::contracts::events::VideoStatus::Ready)
            });
            if ready { break; }
            assert!(std::time::Instant::now() < deadline, "recommendation video did not stage");
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let _ = std::fs::remove_dir_all(&video_root);
    }

    #[test]
    fn pending_preview_work_still_allows_the_audible_video() {
        let state = AppState::new(8);
        let video_root = std::env::temp_dir().join(format!("luno-video-preview-priority-{}", std::process::id()));
        let music_root = std::env::temp_dir().join(format!("luno-video-preview-priority-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&video_root);
        let _ = std::fs::remove_dir_all(&music_root);
        state.set_video_runtime(video_root.clone(), Some(PathBuf::from("/nonexistent/yt-dlp")), None);
        let stager = crate::video::staging::VideoStage::at(&video_root, None).expect("stager");
        stager.record_index("artistsong", "abc123");
        let cached = stager.external_destination(crate::video::staging::Slot::Current, "abc123").unwrap();
        std::fs::write(&cached, b"fake mp4 bytes").unwrap();
        let playlist = music_root.join("Unsorted");
        std::fs::create_dir_all(&playlist).unwrap();
        let path = playlist.join("Artist - Song.wav");
        write_wav_fixture(&path);
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![path])]));
        let library_track = snapshot.tracks[0].id.clone();
        state.set_playing(library_track.clone(), vec![library_track.clone()]);
        let recommendation = TrackId::new("recommendation-track").unwrap();
        let session = PreviewSession::start_prefetch(
            7,
            vec![library_track.clone()],
            0,
            vec![recommendation],
        )
        .unwrap();
        *state.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
        *state.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = true;

        state.kick_video_pipeline();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let ready = state.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|video| {
                video.track_id.as_ref() == Some(&library_track)
                    && matches!(video.status, crate::contracts::events::VideoStatus::Ready)
            });
            if ready { break; }
            assert!(std::time::Instant::now() < deadline, "pending recommendation audio blocked the audible video");
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let _ = std::fs::remove_dir_all(&video_root);
        let _ = std::fs::remove_dir_all(&music_root);
    }

    #[test]
    fn edit_track_metadata_renames_the_file_and_moves_favorites() {
        let root = std::env::temp_dir().join(format!("luno-edit-track-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Unsorted");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("dl-1789755401728-httpswwwyoutubecomwatchv.m4a");
        std::fs::write(&old, b"ID3fake").unwrap();
        let state = AppState::new(4);
        state.set_scan_roots(vec![root.clone()]);
        let id = TrackId::new("metadata:test-edit:0").unwrap();
        state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), old.clone());
        // Favorites store the scanner's canonical path (roots are canonicalized
        // before scanning), so seed the same form the rename will compare.
        let canonical_old = std::fs::canonicalize(&old).unwrap();
        state.set_favorite_path(&canonical_old);

        let envelope = CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "edit-1".into(),
            command: Command::EditTrackMetadata {
                track_id: id,
                artist: "Rick Astley".into(),
                title: "Never Gonna Give You Up".into(),
            },
        };
        let result = state.dispatch(envelope).expect("edit succeeds");
        let new_path = dir.join("Rick Astley - Never Gonna Give You Up.m4a");
        assert!(new_path.is_file(), "renamed file must exist: {:?}", result);
        assert!(!old.exists(), "old filename must be gone");
        assert_eq!(result["title"], "Never Gonna Give You Up");
        assert_eq!(result["artist"], "Rick Astley");
        let favorites = state.favorites.lock().unwrap_or_else(|e| e.into_inner());
        assert!(favorites.contains(std::fs::canonicalize(&new_path).unwrap()), "favorite must follow the rename");
        assert!(!favorites.contains(&canonical_old), "stale favorite path must be cleared");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_track_metadata_refuses_to_overwrite_an_existing_file() {
        let root = std::env::temp_dir().join(format!("luno-edit-clash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Unsorted");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("dl-99.m4a");
        std::fs::write(&old, b"ID3fake").unwrap();
        let occupied = dir.join("Taken.m4a");
        std::fs::write(&occupied, b"ID3fake").unwrap();
        let state = AppState::new(4);
        state.set_scan_roots(vec![root.clone()]);
        let id = TrackId::new("metadata:test-clash:0").unwrap();
        state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), old.clone());

        let envelope = CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "edit-2".into(),
            command: Command::EditTrackMetadata { track_id: id, artist: String::new(), title: "Taken".into() },
        };
        assert!(state.dispatch(envelope).is_err(), "collision must be rejected");
        assert!(old.is_file(), "source file must be untouched on collision");
        assert_eq!(std::fs::read(&occupied).unwrap(), b"ID3fake");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// RED repro (2026-08-25): the recurring "searched a song, clicked it,
    /// and it disappeared / no more matches" report. A click that races a
    /// rescan carries ids minted from the PREVIOUS snapshot. Duplicate stems
    /// let scan order decide which copy keeps the plain id vs `#<path-hash>`,
    /// and re-downloads ADD copies — so entries of the clicked context can
    /// flip meaning or dangle outright. Healing only the clicked track left
    /// the stored queue full of stale ids: Now Playing resolved nothing,
    /// auto-advance skipped, repeat clicks kept failing. Every context entry
    /// must heal onto the CURRENT map under one lock.
    #[cfg(target_os = "macos")]
    #[test]
    fn play_with_context_heals_a_stale_context_across_a_suffix_flip() {
        let state = AppState::new(4);
        let song_a = PathBuf::from("/music/Unsorted/Artist - Song A.m4a");
        let song_a_dup = PathBuf::from("/music/Favorites/Artist - Song A.m4a");
        let song_b = PathBuf::from("/music/Unsorted/Artist - Song B.m4a");
        // Snapshot A: the list the user sees. Song A already has two copies
        // (Favorites sorts first and owns the plain id; Unsorted is hashed),
        // Song B has one.
        state.replace_library(
            Generation(1),
            BTreeMap::from([
                (String::from("Favorites"), vec![song_a_dup.clone()]),
                (String::from("Unsorted"), vec![song_b.clone(), song_a.clone()]),
            ]),
        );
        let map_a = state.track_paths.lock().unwrap_or_else(|e| e.into_inner());
        let clicked = map_a.iter().find(|(_, path)| *path == &song_a_dup).map(|(id, _)| id.clone()).expect("plain id for song A");
        let stale_b = map_a.keys().find(|id| id.0.contains("song-b") || id.0.contains("songb")).cloned()
            .unwrap_or_else(|| TrackId(format!("{}#feedface", "metadata:artistsongb:0")));
        drop(map_a);
        // A fully-dangling variant of song B's id (its copy vanished since render).
        let dangling_b = TrackId(format!("{}#deadbeef", stale_b.0.split('#').next().unwrap()));

        // Snapshot B (the race): the duplicate layout CHANGED — song A's
        // Unsorted copy is gone (re-download cleaned up), so every id the
        // click carried now resolves differently or not at all.
        state.replace_library(
            Generation(2),
            BTreeMap::from([
                (String::from("Unsorted"), vec![song_b.clone(), song_a_dup.clone()]),
            ]),
        );

        // The click arrives carrying ONLY ids from snapshot A.
        let envelope = CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "stale-click".into(),
            command: Command::PlayWithContext {
                track_id: clicked.clone(),
                context: vec![clicked.clone(), dangling_b.clone()],
            },
        };
        let result = state.dispatch(envelope);
        assert!(result.is_ok(), "a fully stale click must still play: {result:?}");

        // EVERY stored queue id must resolve against the CURRENT map, both
        // songs survive the healing (nothing silently dropped), order is
        // preserved, and no raw stale id remains.
        let queue = state.playback.lock().unwrap_or_else(|e| e.into_inner()).queue().to_vec();
        let map = state.track_paths.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(queue.len(), 2, "both songs must survive healing: {queue:?}");
        for id in &queue {
            assert!(map.contains_key(id), "queue kept dangling id {id:?}");
        }
        // First entry = what the user clicked (its canonical owner NOW);
        // second = song B's canonical id.
        assert_eq!(map.get(&queue[0]).as_deref(), Some(&song_a_dup));
        assert_ne!(queue[1], dangling_b, "raw stale id must not be stored");
        assert_eq!(map.get(&queue[1]).as_deref(), Some(&song_b));
    }

    /// The same SetVideoMode command used by the song page must start a real
    /// lookup/download worker while audio is paused. The fake yt-dlp avoids
    /// external network while exercising the complete uncached staging path.
    #[test]
    #[cfg(unix)]
    fn enabling_video_mode_downloads_the_current_video_while_playback_is_paused() {
        use std::os::unix::fs::PermissionsExt;

        let state = AppState::new(8);
        let root = std::env::temp_dir().join(format!("luno-video-paused-command-{}", std::process::id()));
        let video_root = root.join("videos");
        let music_root = root.join("library");
        let helper = root.join("fake-yt-dlp");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&music_root.join("Unsorted")).unwrap();
        std::fs::write(&helper, r#"#!/bin/sh
case " $* " in
  *" --dump-json "*)
    printf '%s\n' '{"id":"paused-video","title":"Song official video","uploader":"Artist","webpage_url":"https://www.youtube.com/watch?v=paused-video"}'
    ;;
  *)
    output=''
    previous=''
    for argument in "$@"; do
      if [ "$previous" = 'output' ]; then output="$argument"; fi
      if [ "$argument" = '-o' ]; then previous='output'; else previous=''; fi
    done
    printf 'synthetic mp4 bytes' > "$output"
    ;;
esac
"#).unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();
        state.set_video_runtime(video_root.clone(), Some(helper), None);

        let track_path = music_root.join("Unsorted/Artist - Song.wav");
        write_wav_fixture(&track_path);
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();

        state.set_playing(id.clone(), vec![id.clone()]);
        // The prior audible ID remains authoritative until an async selected
        // queue load commits. Video mode must stage the selected row here.
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(TrackId::new("previous-audible").unwrap());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Paused;
        // Video works only while the song page is on screen; browsing All Music
        // must never start background downloads (it used to make every click
        // compete with yt-dlp). Open the page, then enable the mode.
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "video-surface-open".into(),
            command: Command::SetVideoSurface { visible: true },
        }).expect("opening the song page should be accepted");
        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "video-mode-paused".into(),
            command: Command::SetVideoMode { enabled: true },
        }).expect("enabling video mode should start staging while paused");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut terminal = String::from("timeout");
        while std::time::Instant::now() < deadline {
            for envelope in state.pending_events() {
                if let crate::contracts::events::Event::VideoState { state: video } = &envelope.event {
                    if video.track_id.as_ref() == Some(&id) {
                        terminal = format!("{:?}", video.status);
                    }
                }
            }
            if terminal.contains("Ready") || terminal.contains("Unavailable") { break; }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(terminal.contains("Ready"), "download staging must complete while paused, got {terminal}");
        assert_eq!(*state.playback_status.lock().unwrap_or_else(|e| e.into_inner()), crate::contracts::types::PlaybackStatus::Paused);
        let current = state.video_current.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(current.as_ref().is_some_and(|video| video.track_id.as_ref() == Some(&id) && video.staged_path.as_ref().is_some_and(|path| std::path::Path::new(path).is_file())));
        assert!(!state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(&id));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn enabling_video_mode_while_browsing_starts_no_background_downloads() {
        let state = AppState::new(8);
        let root = std::env::temp_dir().join(format!("luno-video-browsing-{}", std::process::id()));
        let music_root = root.join("library");
        let helper = root.join("fake-yt-dlp");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&music_root.join("Unsorted")).unwrap();
        std::fs::write(&helper, "#!/bin/sh
exit 1
").unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();
        state.set_video_runtime(root.join("videos"), Some(helper), None);
        let track_path = music_root.join("Unsorted/Artist - Browsing.wav");
        write_wav_fixture(&track_path);
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();
        state.set_playing(id.clone(), vec![id.clone()]);
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Paused;

        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "video-mode-browsing".into(),
            command: Command::SetVideoMode { enabled: true },
        }).expect("enabling video mode while browsing should be accepted");

        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(state.video_current.lock().unwrap_or_else(|e| e.into_inner()).is_none(), "browsing must not stage video");
        assert!(state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        assert!(!state.pending_events().iter().any(|envelope| matches!(
            &envelope.event,
            crate::contracts::events::Event::VideoState { state: video } if video.track_id.as_ref() == Some(&id)
        )), "no video work may start while the song page is closed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn enabling_video_mode_is_not_blocked_by_missing_video_runtime() {
        let state = AppState::new(8);
        let music_root = std::env::temp_dir().join(format!("luno-video-no-helper-lib-{}", std::process::id()));
        let playlist_dir = music_root.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        let track_path = playlist_dir.join("Artist - Song.wav");
        write_wav_fixture(&track_path);
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();
        state.set_playing(id.clone(), vec![id.clone()]);
        *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Paused;

        state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "video-mode-no-helper".into(),
            command: Command::SetVideoMode { enabled: true },
        }).expect("mode intent is independent of video runtime availability");

        assert!(state.video_mode_enabled(), "the UI must be able to enter mode and run its retry path");
        let error = state.video_stage_track(id).expect_err("the separate stage request still reports the missing runtime");
        assert_eq!(error.code, ErrorCode::Unavailable);
        let _ = std::fs::remove_dir_all(&music_root);
    }

    /// REGRESSION (2026-08-25): a Loading slot whose worker died (superseded
    /// mid-search by the old double-kick race) used to be skipped by every
    /// later pipeline pass — "Loading video preview..." forever while the
    /// song sat paused. A corpse must restage.
    #[test]
    fn kick_restages_a_loading_slot_with_no_live_worker() {
        let state = AppState::new(8);
        let video_root = std::env::temp_dir().join(format!("luno-video-corpse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&video_root);
        state.set_video_runtime(video_root.clone(), Some(PathBuf::from("/nonexistent/yt-dlp")), None);
        let stager = crate::video::staging::VideoStage::at(&video_root, None).expect("stager");
        stager.record_index("artistsong", "abc123");
        let cached = stager.external_destination(crate::video::staging::Slot::Current, "abc123").unwrap();
        std::fs::write(&cached, b"fake mp4 bytes").unwrap();

        let music_dir = std::env::temp_dir().join(format!("luno-video-corpse-lib-{}", std::process::id()));
        let playlist_dir = music_dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        let track_path = playlist_dir.join("Artist - Song.m4a");
        std::fs::write(&track_path, b"placeholder audio").unwrap();
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();

        state.set_playing(id.clone(), vec![id.clone()]);
        *state.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = true;
        // Install the CORPSE: Loading, owned by this track, NO inflight marker.
        *state.video_current.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::contracts::events::VideoState {
            track_id: Some(id.clone()),
            source_url: None,
            staged_path: None,
            status: crate::contracts::events::VideoStatus::Loading,
            position_ms: 0,
            download_progress: None,
            revision: None,
            fullscreen: false,
            generation: Generation(7),
        });

        state.kick_video_pipeline();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut terminal = String::from("timeout");
        while std::time::Instant::now() < deadline {
            for envelope in state.pending_events() {
                if let crate::contracts::events::Event::VideoState { state: video } = &envelope.event {
                    if video.track_id.as_ref() == Some(&id) { terminal = format!("{:?}", video.status); }
                }
            }
            if terminal.contains("Ready") || terminal.contains("Unavailable") { break; }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(terminal.contains("Ready"), "a dead Loading slot must restage, got {terminal}");
        let _ = std::fs::remove_dir_all(&video_root);
        let _ = std::fs::remove_dir_all(&music_dir);
    }

    /// REGRESSION (2026-08-25): resuming after a long pause must find the
    /// video ALREADY staged ("ready to go"), not start loading on resume.
    /// Resume now runs a catch-up pipeline pass when the current track's
    /// video is unresolved. The audio backend intentionally has nothing
    /// loaded here — its error proves the kick happens BEFORE audio work.
    #[test]
    fn resume_kicks_the_video_pipeline_when_the_current_video_is_unresolved() {
        let state = AppState::new(8);
        let video_root = std::env::temp_dir().join(format!("luno-video-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&video_root);
        state.set_video_runtime(video_root.clone(), Some(PathBuf::from("/nonexistent/yt-dlp")), None);
        let stager = crate::video::staging::VideoStage::at(&video_root, None).expect("stager");
        stager.record_index("artistsong", "abc123");
        let cached = stager.external_destination(crate::video::staging::Slot::Current, "abc123").unwrap();
        std::fs::write(&cached, b"fake mp4 bytes").unwrap();

        let music_dir = std::env::temp_dir().join(format!("luno-video-resume-lib-{}", std::process::id()));
        let playlist_dir = music_dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        let track_path = playlist_dir.join("Artist - Song.m4a");
        std::fs::write(&track_path, b"placeholder audio").unwrap();
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), vec![track_path])]));
        let id = snapshot.tracks[0].id.clone();

        state.set_playing(id.clone(), vec![id.clone()]);
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Paused;
        *state.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = true;
        // Catch-up staging is scoped to the song page (the video surface).
        state
            .dispatch(CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "resume-surface".into(),
                command: Command::SetVideoSurface { visible: true },
            })
            .unwrap();

        let result = state.dispatch(CommandEnvelope {
            version: CONTRACT_VERSION,
            request_id: "resume".into(),
            command: Command::Resume,
        });
        // Backend has no loaded track in this harness; the audio failure is
        // expected and irrelevant — the catch-up kick must have run already.
        let _ = result;

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut terminal = String::from("timeout");
        while std::time::Instant::now() < deadline {
            for envelope in state.pending_events() {
                if let crate::contracts::events::Event::VideoState { state: video } = &envelope.event {
                    if video.track_id.as_ref() == Some(&id) { terminal = format!("{:?}", video.status); }
                }
            }
            if terminal.contains("Ready") || terminal.contains("Unavailable") { break; }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(terminal.contains("Ready"), "resume must catch up the video pipeline, got {terminal}");
        let _ = std::fs::remove_dir_all(&video_root);
        let _ = std::fs::remove_dir_all(&music_dir);
    }

    /// RED repro (2026-08-23 evening): with video mode ON the song page sat on
    /// "Loading video preview..." forever even though the staging store held
    /// the fully downloaded MP4. Drives the REAL pipeline: play a queued
    #[test]
    fn long_uploads_skip_the_background_hd_upgrade() {
        // A 51-minute mix at 1080p is ~1.7 GB and shares the single download
        // worker with the video the user is watching, so long uploads stay on
        // the quick tier.
        assert!(video_should_upgrade(Some(4 * 60 * 1000)), "a music video upgrades");
        assert!(video_should_upgrade(None), "unknown duration keeps upgrading");
        assert!(!video_should_upgrade(Some(51 * 60 * 1000)), "a long mix must not pull a multi-GB upgrade");
    }

    /// REGRESSION (2026-11-24): the interactive video download queued behind a
    /// successor (future-song) prefetch on the single yt-dlp worker, so the
    /// video the user was waiting on appeared minutes late. A stage request
    /// must abort the background pass before submitting its own download.
    #[test]
    fn interactive_stage_preempts_successor_prefetch_before_downloading() {
        let state = AppState::new(4);
        let root = std::env::temp_dir().join(format!("luno-video-preempt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let playlist = root.join("Unsorted");
        std::fs::create_dir_all(&playlist).unwrap();
        let file = playlist.join("Artist - Song.m4a");
        std::fs::write(&file, b"placeholder audio").unwrap();
        let snapshot = state.replace_library(
            Generation(1),
            BTreeMap::from([("Unsorted".to_string(), vec![file])]),
        );
        let track = snapshot.tracks[0].id.clone();
        state.set_video_runtime(root.join("videos"), Some(std::path::PathBuf::from("/nonexistent/yt-dlp")), None);
        *state.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = true;

        state
            .dispatch(crate::contracts::CommandEnvelope {
                version: CONTRACT_VERSION,
                request_id: "preempt".into(),
                command: Command::VideoStage { track_id: track },
            })
            .expect("stage request accepted");

        assert!(
            state.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).load(Ordering::Acquire),
            "interactive staging must abort an in-flight successor prefetch"
        );
        assert!(
            !*state.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()),
            "the cancelled pass must not keep the running gate closed"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// track, kick the video-mode pipeline exactly as the play hook does, and
    /// require the current track to reach Ready. Network-dependent,
    /// hence #[ignore] — run explicitly:
    ///   cargo test --lib video_mode_auto_stage_reaches_ready -- --ignored --nocapture
    #[test]
    #[ignore]
    fn video_mode_auto_stage_reaches_ready() {
        fn command(request_id: &str, cmd: Command) -> CommandEnvelope {
            CommandEnvelope { version: CONTRACT_VERSION, request_id: request_id.into(), command: cmd }
        }
        let state = AppState::new(8);
        let bin = crate::test_support::resources_bin();
        let video_root = std::env::temp_dir().join(format!("luno-video-mode-e2e-{}", std::process::id()));
        state.set_video_runtime(video_root.clone(), Some(bin.join("yt-dlp")), Some(bin.clone()));

        let music_dir = std::env::temp_dir().join(format!("luno-video-mode-lib-{}", std::process::id()));
        let playlist_dir = music_dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        let mut ids = Vec::new();
        for name in ["Rick Astley - Never Gonna Give You Up.m4a", "Fixture Artist Two - Second Song.m4a", "Fixture Artist Three - Third Song.m4a"] {
            let path = playlist_dir.join(name);
            std::fs::write(&path, b"placeholder audio bytes").unwrap();
            ids.push(path);
        }
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([(String::from("Unsorted"), ids)]));
        let track_id = |title: &str| snapshot.tracks.iter().find(|t| t.title == title).map(|t| t.id.clone()).unwrap();
        let first = track_id("Never Gonna Give You Up");

        // Persisted home so the backend-side toggle can save; then enable mode.
        let home = std::env::temp_dir().join(format!("luno-video-mode-home-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        *state.settings_home.lock().unwrap_or_else(|e| e.into_inner()) = Some(home.clone());
        let result = state.dispatch(command("vm-on", Command::SetVideoMode { enabled: true }));
        eprintln!("[e2e] set_video_mode -> {result:?}");

        // Play the first track with a queue behind it (prefetch targets).
        state.set_playing(first.clone(), snapshot.tracks.iter().map(|t| t.id.clone()).collect());
        // Mirror the play_with_context hook exactly.
        state.kick_video_pipeline();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(150);
        let mut final_status = String::from("timeout");
        while std::time::Instant::now() < deadline {
            for envelope in state.pending_events() {
                if let crate::contracts::events::Event::VideoState { state: video } = &envelope.event {
                    if video.track_id.as_ref() == Some(&first) {
                        eprintln!("[e2e] video event: status={:?} staged={:?} gen={}", video.status, video.staged_path, video.generation.0);
                        final_status = format!("{:?}", video.status);
                    }
                }
            }
            if final_status.contains("Ready") || final_status.contains("Unavailable") { break; }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        eprintln!("[e2e] FINAL STATUS for current track: {final_status}");
        let entries: Vec<_> = std::fs::read_dir(&video_root).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect::<Vec<_>>()).unwrap_or_default();
        eprintln!("[e2e] staged files: {entries:?} (prefetch populates next-*.mp4 when the synthetic titles match YouTube results)");
        assert_eq!(final_status, "Ready", "current track must reach Ready with video mode on");
    }

    #[test]
    #[ignore]
    fn video_stage_real_pipeline() {
        fn command(request_id: &str, cmd: Command) -> CommandEnvelope {
            CommandEnvelope { version: CONTRACT_VERSION, request_id: request_id.into(), command: cmd }
        }
        let state = AppState::new(4);
        let bin = crate::test_support::resources_bin();
        assert!(bin.join("yt-dlp").is_file(), "bundled yt-dlp missing");
        let video_root = std::env::temp_dir().join(format!("luno-video-e2e-{}", std::process::id()));
        state.set_video_runtime(video_root.clone(), Some(bin.join("yt-dlp")), Some(bin.clone()));

        // A file whose FILENAME parses into artist/title like real libraries.
        let music_dir = std::env::temp_dir().join(format!("luno-video-lib-{}", std::process::id()));
        let playlist_dir = music_dir.join("Unsorted");
        std::fs::create_dir_all(&playlist_dir).unwrap();
        // This macOS decomposed artist spelling previously rejected the exact
        // provider result before any downloader was started.
        let track_path = playlist_dir.join("L'inde\u{301}cis - Full Performance (Chillhop Live Session).m4a");
        std::fs::write(&track_path, b"placeholder audio bytes").unwrap();
        state.replace_library(
            Generation(1),
            BTreeMap::from([(String::from("Unsorted"), vec![track_path])]),
        );
        let track_id = {
            let paths = state.track_paths.lock().unwrap_or_else(|e| e.into_inner());
            paths.keys().next().cloned().expect("library must expose the fixture track")
        };

        state.set_playing(track_id.clone(), vec![track_id.clone()]);
        *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Paused;
        let result = state.dispatch(command("video-e2e", Command::SetVideoMode { enabled: true }));
        eprintln!("[e2e] dispatch acknowledged: {result:?}");
        assert!(result.is_ok(), "the song-page mode command must succeed");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
        let mut final_status = String::from("timeout");
        let mut quick_ready = false;
        let mut high_ready = false;
        let mut staged_path: Option<PathBuf> = None;
        while std::time::Instant::now() < deadline {
            // Drain so each event prints once (otherwise the growing pending
            // queue re-prints the same envelope every poll and hides progress).
            for envelope in state.pending_events() {
                state.acknowledge_event(&envelope.event_id);
                if let crate::contracts::events::Event::VideoState { state: video } = &envelope.event {
                    eprintln!("[e2e] video event: status={:?} progress={:?} staged={:?} gen={}", video.status, video.download_progress, video.staged_path, video.generation.0);
                    final_status = format!("{:?}", video.status);
                    if matches!(video.status, crate::contracts::events::VideoStatus::Ready | crate::contracts::events::VideoStatus::Playing | crate::contracts::events::VideoStatus::Paused) {
                        quick_ready = true;
                        staged_path = video.staged_path.as_ref().map(PathBuf::from);
                        high_ready |= video.revision.is_some_and(|revision| revision >= 2);
                    }
                }
            }
            if high_ready || final_status.contains("Unavailable") { break; }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        eprintln!("[e2e] FINAL STATUS: {final_status}");
        let entries: Vec<_> = std::fs::read_dir(&video_root).map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default();
        eprintln!("[e2e] staged files: {entries:?}");
        assert!(quick_ready, "pipeline never published the quick tier: {final_status}");
        assert!(high_ready, "pipeline never published the high-tier replacement: {final_status}");
        assert_eq!(*state.playback_status.lock().unwrap_or_else(|e| e.into_inner()), crate::contracts::types::PlaybackStatus::Paused);
        let staged_path = staged_path.expect("ready video path");
        let stream = crate::video::stream::response_for(
            &video_root,
            "GET",
            &staged_path.to_string_lossy(),
            Some("bytes=0-1023"),
        );
        assert_eq!(stream.status(), 206);
        assert!(!stream.body().is_empty());

        let probe = std::process::Command::new(bin.join("ffprobe"))
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"])
            .arg(&staged_path)
            .output()
            .expect("ffprobe staged video");
        assert!(probe.status.success());
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "h264");
        let probe = std::process::Command::new(bin.join("ffprobe"))
            .args(["-v", "error", "-select_streams", "a:0", "-show_entries", "stream=codec_name", "-of", "csv=p=0"])
            .arg(&staged_path)
            .output()
            .expect("ffprobe staged audio");
        assert!(probe.status.success());
        assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "aac");
    }

    #[test]
    fn failed_event_delivery_preserves_event_until_acknowledged() {
        let state = AppState::new(1);
        state.set_event_sink(StdArc::new(|_| Err("emit failed".into())));
        let event = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        );
        state.publish(event.clone());
        assert_eq!(state.pending_events(), vec![event.clone()], "publishing only queues");

        assert!(state.drain_events(|_| Err("emit failed".into())).is_err());
        let pending = state.pending_events();
        assert_eq!(pending[0], event);
        assert!(matches!(pending[1].event, Event::Error { .. }));

        state.acknowledge_event(&pending[0].event_id);
        assert_eq!(state.pending_events().len(), 1);
    }

    #[test]
    fn delivery_error_id_is_outside_domain_sequence() {
        let state = AppState::new(1);
        state.set_event_sink(StdArc::new(|_| Err("offline".into())));
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        let ids: Vec<_> = state
            .pending_events()
            .into_iter()
            .map(|event| event.event_id)
            .collect();
        assert_eq!(ids[0], "event-1");
        assert!(ids[1]
            .strip_prefix("delivery-error-")
            .is_some_and(|id| id.parse::<u64>().is_ok()));
        assert_ne!(ids[1], "delivery-error-2");
    }

    #[test]
    fn media_commands_follow_the_playback_status() {
        use crate::contracts::{events::Command, types::PlaybackStatus};
        use crate::platform::media_session::MediaCommand;
        let track = || Some(TrackId("t1".into()));
        assert!(matches!(
            AppState::media_playback_command(MediaCommand::Toggle, PlaybackStatus::Playing, None),
            Some(Command::Pause)
        ));
        assert!(matches!(
            AppState::media_playback_command(MediaCommand::Toggle, PlaybackStatus::Paused, None),
            Some(Command::Resume)
        ));
        assert!(matches!(
            AppState::media_playback_command(MediaCommand::Toggle, PlaybackStatus::Stopped, track()),
            Some(Command::Play { .. })
        ));
        assert!(AppState::media_playback_command(MediaCommand::Toggle, PlaybackStatus::Stopped, None).is_none());
        assert!(AppState::media_playback_command(MediaCommand::Play, PlaybackStatus::Playing, None).is_none());
        assert!(AppState::media_playback_command(MediaCommand::Pause, PlaybackStatus::Paused, None).is_none());
        assert!(matches!(
            AppState::media_playback_command(MediaCommand::Pause, PlaybackStatus::Playing, None),
            Some(Command::Pause)
        ));
        assert!(matches!(AppState::media_playback_command(MediaCommand::Next, PlaybackStatus::Playing, None), Some(Command::Next)));
        assert!(matches!(
            AppState::media_playback_command(MediaCommand::Previous, PlaybackStatus::Paused, None),
            Some(Command::Previous)
        ));
        assert!(matches!(AppState::media_playback_command(MediaCommand::Stop, PlaybackStatus::Playing, None), Some(Command::Pause)));
    }

    #[test]
    fn event_drain_has_one_consumer_and_requeues_failures() {
        let state = AppState::new(1);
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        let worker_state = state.clone();
        let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
        let release = entered.clone();
        let first = std::thread::spawn(move || {
            worker_state
                .drain_events(|_| {
                    release.wait();
                    std::thread::sleep(Duration::from_millis(20));
                    Ok(())
                })
                .unwrap()
        });
        entered.wait();
        assert_eq!(state.drain_events(|_| Ok(())).unwrap(), false);
        assert_eq!(first.join().unwrap(), true);

        let pending = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 1,
                status: RootStatus::Scanned,
            },
        );
        state.publish(pending.clone());
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        let queued = state.pending_events();
        assert_eq!(queued[0], pending, "a failed drain keeps the event for retry");
        assert_eq!(queued.len(), 2, "one delivery error accompanies the stuck backlog");
    }

    #[test]
    fn panicking_worker_is_a_shutdown_failure() {
        let state = AppState::new(1);
        state
            .submit(TaskSpec::new("panic", Generation(1), None), |_| -> () {
                panic!("worker failure")
            })
            .unwrap();
        let report = state.shutdown_events(
            crate::contracts::events::ShutdownReason::System,
            Duration::from_secs(1),
        );
        assert!(report.failed);
        assert!(!report.timed_out);
        assert!(state.events().iter().any(|event| matches!(
            event.event,
            Event::Shutdown {
                envelope: ShutdownEnvelope {
                    state: ShutdownState::Failed,
                    ..
                }
            }
        )));
    }

    #[test]
    fn preview_worker_panic_becomes_a_terminal_row_failure() {
        let key = TrackId::new("recommendation").unwrap();
        let completion = prepare_one_safely(&key, || panic!("simulated preview worker failure"));
        assert!(matches!(completion, PreviewCompletion::Failed { key: failed, error }
            if failed == "recommendation" && error.contains("panicked")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shutdown_waits_for_an_accepted_responsive_control() {
        let state = AppState::with_preview_store(PreviewAssetStore::at(unique_home("shutdown-control")).unwrap(), 4);
        let probe = PlaybackProbe::default();
        let mut backend = probe.clone();
        backend.load(Path::new("fixture.wav")).unwrap();
        backend.play().unwrap();
        *state.audio.lock().unwrap() = Box::new(backend);
        *state.playback_status.lock().unwrap() = crate::contracts::types::PlaybackStatus::Playing;
        let owner = state.playback_owner_lock();
        let pause_state = state.clone();
        let pause = std::thread::spawn(move || pause_state.dispatch(CommandEnvelope { version: 1, request_id: "accepted-pause".into(), command: Command::Pause }));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let accepted = loop {
            if state.responsive_admission.try_write().is_err() { break true; }
            if std::time::Instant::now() >= deadline { break false; }
            std::thread::yield_now();
        };
        let shutdown_state = state.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let shutdown = std::thread::spawn(move || {
            let report = shutdown_state.shutdown_events(crate::contracts::events::ShutdownReason::System, Duration::from_secs(1));
            done_tx.send(report).unwrap();
        });
        let prematurely_closed = done_rx.recv_timeout(Duration::from_millis(50)).is_ok() || state.is_closing();
        drop(owner);
        pause.join().unwrap().unwrap();
        shutdown.join().unwrap();
        assert!(accepted, "Pause must have entered its lifetime boundary");
        assert!(!prematurely_closed, "shutdown must wait for admitted transport before audio teardown");
        assert!(state.is_closing());
        assert!(!probe.snapshot().4);
    }

    #[test]
    fn shutdown_admission_barrier_is_active_before_requested_event() {
        let state = AppState::new(1);
        let observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed_sink = observed.clone();
        let sink_state = state.clone();
        state.set_event_sink(StdArc::new(move |event| {
            if matches!(
                &event.event,
                Event::Shutdown {
                    envelope: ShutdownEnvelope {
                        state: ShutdownState::Requested,
                        ..
                    }
                }
            ) {
                observed_sink.store(
                    sink_state.is_closing(),
                    std::sync::atomic::Ordering::Release,
                );
            }
            Ok(())
        }));
        state.shutdown_events(
            crate::contracts::events::ShutdownReason::System,
            Duration::from_secs(1),
        );
        assert!(observed.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn publication_is_serialized_and_latest_events_replay() {
        let state = AppState::new(1);
        let delivered = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        state.set_event_sink(StdArc::new(move |event| {
            sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(event.event_id.clone());
            Ok(())
        }));
        let snapshot = state.event(
            Generation(1),
            Event::LibrarySnapshot {
                snapshot: state.library(),
            },
        );
        let shutdown = state.event(
            Generation(0),
            Event::Shutdown {
                envelope: ShutdownEnvelope {
                    version: CONTRACT_VERSION,
                    state: ShutdownState::Complete,
                    reason: crate::contracts::events::ShutdownReason::System,
                },
            },
        );
        state.publish(snapshot.clone());
        state.publish(shutdown.clone());
        *delivered.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
        state.replay_latest();
        assert_eq!(
            *delivered.lock().unwrap_or_else(|e| e.into_inner()),
            vec![snapshot.event_id, shutdown.event_id]
        );
    }

    /// The inverse of the old guarantee: publication must NOT wait for an
    /// in-flight sink delivery (2026-11-20 complaint). The sink owns delivery
    /// on the pump thread, so a blocked emit leaves publishers free and the
    /// queue still delivers in event-id order once the sink recovers.
    #[test]
    fn publication_does_not_wait_for_an_in_flight_delivery() {
        let state = AppState::new(1);
        let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
        let release = std::sync::Arc::new(std::sync::Barrier::new(2));
        let delivered = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        let sink_release = release.clone();
        let sink_entered = entered.clone();
        state.set_event_sink(StdArc::new(move |event| {
            sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(event.event_id.clone());
            if event.event_id == "event-1" {
                sink_entered.wait();
                sink_release.wait();
            }
            Ok(())
        }));
        let first = state.event(Generation(1), Event::LibraryRootStatus { root_index: 0, status: RootStatus::Scanned });
        let second = state.event(Generation(1), Event::LibraryRootStatus { root_index: 1, status: RootStatus::Scanned });
        state.start_event_delivery_pump();
        state.publish(first);
        entered.wait();

        // The sink is blocked mid-delivery; publishing must still be instant.
        let second_state = state.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let publisher = std::thread::spawn(move || {
            second_state.publish(second);
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("publication must not wait for an in-flight delivery");
        publisher.join().unwrap();
        release.wait();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*delivered.lock().unwrap_or_else(|e| e.into_inner()), vec!["event-1", "event-2"]);
        state.stop_event_delivery();
    }

    #[test]
    fn allocated_event_ids_publish_in_allocation_order() {
        let state = AppState::new(1);
        let delivered = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        state.set_event_sink(StdArc::new(move |event| {
            sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(event.event_id);
            Ok(())
        }));
        let first = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        );
        let second = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 1,
                status: RootStatus::Scanned,
            },
        );
        state.publish(second);
        state.publish(first);
        assert!(
            delivered.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "publishing never delivers on the caller"
        );
        state.start_event_delivery_pump();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while delivered.lock().unwrap_or_else(|e| e.into_inner()).len() < 2
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*delivered.lock().unwrap_or_else(|e| e.into_inner()), vec!["event-1", "event-2"]);
    }

    #[test]
    fn retry_without_sink_reports_buffered_events() {
        let state = AppState::new(1);
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        assert_eq!(state.retry_event_delivery(Duration::ZERO), 1);
    }

    #[test]
    fn retry_reports_an_active_drainer_until_it_finishes() {
        let state = AppState::new(1);
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        let entered = std::sync::Arc::new(std::sync::Barrier::new(2));
        let release = entered.clone();
        let worker_state = state.clone();
        let worker_entered = entered.clone();
        let worker_release = release.clone();
        let worker = std::thread::spawn(move || {
            worker_state.drain_events(|_| {
                worker_entered.wait();
                worker_release.wait();
                Ok(())
            })
        });
        entered.wait();
        assert_eq!(state.retry_event_delivery(Duration::ZERO), 1);
        release.wait();
        assert_eq!(worker.join().unwrap(), Ok(true));
        assert_eq!(state.retry_event_delivery(Duration::ZERO), 0);
    }

    #[test]
    fn replay_uses_the_pending_order_without_duplicates() {
        let state = AppState::new(1);
        let snapshot = state.event(
            Generation(1),
            Event::LibrarySnapshot {
                snapshot: state.library(),
            },
        );
        let shutdown = state.event(
            Generation(0),
            Event::Shutdown {
                envelope: ShutdownEnvelope {
                    version: CONTRACT_VERSION,
                    state: ShutdownState::Complete,
                    reason: crate::contracts::events::ShutdownReason::System,
                },
            },
        );
        state.publish(snapshot.clone());
        state.publish(shutdown.clone());
        let delivered = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        state.set_event_sink(StdArc::new(move |event| {
            sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(event.event_id);
            Ok(())
        }));

        state.replay_latest();

        assert_eq!(
            *delivered.lock().unwrap_or_else(|e| e.into_inner()),
            vec![snapshot.event_id.clone(), shutdown.event_id.clone()]
        );
        assert!(state.pending_events().is_empty());
        state.replay_latest();
        assert_eq!(
            *delivered.lock().unwrap_or_else(|e| e.into_inner()),
            vec![snapshot.event_id, shutdown.event_id]
        );
    }

    #[test]
    fn publication_queues_new_events_behind_a_failed_delivery() {
        let state = AppState::new(1);
        let attempts = StdArc::new(Mutex::new(Vec::new()));
        let fail_first = StdArc::new(AtomicBool::new(true));
        let first = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        );
        let second = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 1,
                status: RootStatus::Scanned,
            },
        );

        state.publish(first);
        state.publish(second);
        assert!(
            attempts.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "publishing never delivers on the caller"
        );
        // Drving delivery with explicit drains (instead of a threaded pump)
        // keeps this deterministic on a loaded test machine: the first attempt
        // fails once, keeping both events plus one delivery error queued; the
        // second attempt preserves event-id order.
        let record = |event: &EventEnvelope| {
            attempts.lock().unwrap_or_else(|e| e.into_inner()).push(event.event_id.clone());
            if event.event_id == "event-1" && fail_first.swap(false, Ordering::AcqRel) {
                Err("offline".into())
            } else {
                Ok(())
            }
        };
        assert!(state.drain_events(record).is_err());
        assert!(state.drain_events(record).is_ok());
        assert_eq!(
            *attempts.lock().unwrap_or_else(|e| e.into_inner()),
            vec!["event-1", "event-1", "event-2", "delivery-error-1"]
        );
        assert!(state.pending_events().is_empty(), "ordering preserved and the backlog drained");
        assert_eq!(state.retry_event_delivery(Duration::ZERO), 0);
    }


    #[test]
    fn panicking_delivery_resets_the_drainer() {
        let state = AppState::new(1);
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        assert!(state.drain_events(|_| panic!("sink panic")).is_err());
        assert_eq!(state.drain_events(|_| Ok(())), Ok(true));
    }

    /// A webview that stops accepting events must not grow the pending queue
    /// without limit (each insert used to re-sort the whole backlog) or turn
    /// every retry into another error envelope.
    #[test]
    fn a_stuck_webview_cannot_grow_the_delivery_backlog_unboundedly() {
        let state = AppState::new(1);
        state.set_event_sink(StdArc::new(|_| Err("offline".into())));
        let snapshot = |generation: u64| crate::contracts::types::PlaybackSnapshot {
            queue: Some(vec![TrackId("track".into())]),
            current_index: Some(0),
            audible_track_id: Some(TrackId("track".into())),
            shuffle: false,
            repeat: ContractRepeatMode::Off,
            position_ms: generation,
            duration_ms: Some(1_000),
            status: crate::contracts::types::PlaybackStatus::Playing,
            generation: Generation(generation),
        };
        for generation in 1..=(MAX_PENDING_EVENTS as u64 + 100) {
            let snapshot = snapshot(generation);
            let envelope_generation = snapshot.generation;
            state.publish(state.event(envelope_generation, Event::PlaybackSnapshot { snapshot }));
        }
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        let pending = state.pending_events();
        assert!(
            pending.len() <= MAX_PENDING_EVENTS + 1,
            "a stuck webview must not grow the backlog past its bound, got {}",
            pending.len()
        );
        let errors = pending
            .iter()
            .filter(|event| matches!(event.event, Event::Error { .. }))
            .count();
        assert_eq!(errors, 1, "repeated failures must coalesce into one delivery error");
        // Newest telemetry survives; the oldest snapshots were dropped.
        assert!(pending.iter().any(|event| matches!(
            &event.event,
            Event::PlaybackSnapshot { snapshot } if snapshot.position_ms == MAX_PENDING_EVENTS as u64 + 100
        )));
    }

    #[test]
    fn panicking_batch_retries_only_undelivered_suffix() {
        let state = AppState::new(1);
        for index in 0..3 {
            state.publish(state.event(
                Generation(1),
                Event::LibraryRootStatus {
                    root_index: index,
                    status: RootStatus::Scanned,
                },
            ));
        }
        let delivered = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = delivered.clone();
        assert!(state
            .drain_events(|event| {
                seen.lock().unwrap_or_else(|e| e.into_inner()).push(event.event_id.clone());
                if event.event_id == "event-2" {
                    panic!("sink panic");
                }
                Ok(())
            })
            .is_err());
        assert_eq!(*delivered.lock().unwrap_or_else(|e| e.into_inner()), vec!["event-1", "event-2"]);
        assert_eq!(
            state
                .pending_events()
                .iter()
                .map(|event| event.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["event-2", "event-3", "delivery-error-1"],
            "only the undelivered suffix is retried, with one delivery error"
        );
    }

    #[test]
    fn discarded_event_id_does_not_block_later_publication() {
        let state = AppState::new(1);
        let orphan = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        );
        let later = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 1,
                status: RootStatus::Scanned,
            },
        );
        state.discard_event(&orphan.event_id);
        state.publish(later);
        assert_eq!(
            state
                .pending_events()
                .iter()
                .map(|event| event.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["event-2"]
        );
    }

    #[test]
    fn discarding_unpublished_event_removes_its_buffered_envelope() {
        let state = AppState::new(1);
        let first = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        );
        let second = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 1,
                status: RootStatus::Scanned,
            },
        );
        state.publish(second.clone());
        state.discard_event(&second.event_id);
        state.publish(first);
        assert_eq!(
            state
                .pending_events()
                .iter()
                .map(|event| event.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["event-1"]
        );
    }

    #[test]
    fn discard_rejects_future_and_repeated_ids() {
        let state = AppState::new(1);
        state.discard_event("event-99");
        let event = state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        );
        state.discard_event("event-99");
        state.publish(event);
        assert_eq!(
            state
                .pending_events()
                .iter()
                .map(|event| event.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["event-1"]
        );
    }

    #[test]
    fn delivery_error_ids_are_separate_and_monotonic() {
        let state = AppState::new(1);
        state.set_event_sink(StdArc::new(|_| Err("offline".into())));
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        let first_ids: Vec<_> = state
            .events()
            .into_iter()
            .map(|event| event.event_id)
            .collect();
        assert_eq!(first_ids, vec!["event-1", "delivery-error-1"]);
        state.acknowledge_event("delivery-error-1");
        assert!(state
            .events()
            .iter()
            .all(|event| event.event_id != "delivery-error-1"));
        state.acknowledge_event("event-1");
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 1,
                status: RootStatus::Scanned,
            },
        ));
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        let errors: Vec<_> = state
            .events()
            .into_iter()
            .filter(|event| matches!(event.event, Event::Error { .. }))
            .map(|event| event.event_id)
            .collect();
        assert_eq!(errors, vec!["delivery-error-2"]);
    }

    #[test]
    fn delivery_error_counter_exhaustion_reports_without_unsafe_id() {
        let state = AppState::new(1);
        state
            .next_delivery_error
            .store(MAX_SAFE_EVENT_ID, Ordering::Relaxed);
        state.set_event_sink(StdArc::new(|_| Err("offline".into())));
        state.publish(state.event(
            Generation(1),
            Event::LibraryRootStatus {
                root_index: 0,
                status: RootStatus::Scanned,
            },
        ));
        assert!(state.drain_events(|_| Err("offline".into())).is_err());
        assert!(state.delivery_failure().is_some());
        assert!(state
            .events()
            .iter()
            .all(|event| !event.event_id.starts_with("delivery-error-")));
    }
}

/// Bound the pending delivery backlog. A webview that stops accepting events
/// must never turn the queue into an unbounded allocation or make every later
/// insert slower (the 2026-11-20 "app degrades until restart" report).
const MAX_PENDING_EVENTS: usize = 512;

/// A selection made while storage is already busy (or within this window of
/// another selection) belongs to a skip burst. Only the track the user settles
/// on should touch storage; abandoned selections must not queue their own file
/// opens behind the wanted one.
const SELECTION_BURST_WINDOW: Duration = Duration::from_millis(250);
/// Quiet period a burst selection waits for before opening its file, and the
/// hard cap on that wait.
const SELECTION_SETTLE: Duration = Duration::from_millis(120);
const SELECTION_SETTLE_MAX: Duration = Duration::from_millis(250);

/// Durability cadence for listening counts. Saves are coalesced because each
/// one rewrites the whole JSON file with several fsyncs; per-start durability
/// put that cost (and its writer lock) on the transport path.
const STATS_PERSIST_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_000);

fn event_sort_key(event: &EventEnvelope) -> u64 {
    if crate::contracts::is_delivery_error_event_id(&event.event_id) {
        return u64::MAX;
    }
    event
        .event_id
        .strip_prefix("event-")
        .and_then(|id| id.parse::<u64>().ok())
        .unwrap_or(u64::MAX)
}

fn sort_events(events: &mut [EventEnvelope]) {
    events.sort_by_key(event_sort_key);
}

/// Drop the oldest replacable telemetry when a stuck sink has built a
/// backlog. Control envelopes, errors, job results, saves, and playlist data
/// carry outcomes the UI must still observe, so they are never dropped.
fn clamp_pending_events(events: &mut Vec<EventEnvelope>) {
    while events.len() > MAX_PENDING_EVENTS {
        let Some(index) = events.iter().position(|event| matches!(
            event.event,
            Event::PlaybackSnapshot { .. }
                | Event::VideoState { .. }
                | Event::QueueChanged { .. }
                | Event::TrackStarted { .. }
        )) else {
            return;
        };
        events.remove(index);
    }
}

/// A consumer slower than the publisher must see the newest state, not replay
/// a stale sequence. Oversized backlogs keep only the latest whole-state event
/// per domain; deltas (track starts, saves, errors) and control survive.
const COALESCE_AFTER: usize = 8;

fn coalescible_key(event: &EventEnvelope) -> Option<String> {
    match &event.event {
        // A queue-carrying snapshot is the ONLY carrier of a new queue (later
        // position-only ticks omit it), so it must never be coalesced away.
        Event::PlaybackSnapshot { snapshot } if snapshot.queue.is_none() => Some("playback".to_string()),
        Event::PlaybackSnapshot { .. } => None,
        Event::PlayStatisticsSnapshot { .. } => Some("play_statistics".to_string()),
        Event::VideoState { .. } => Some("video".to_string()),
        Event::QueueChanged { .. } => Some("queue".to_string()),
        Event::LibrarySnapshot { .. } => Some("library".to_string()),
        Event::DiscoverSnapshot { .. } => Some("discover".to_string()),
        Event::PreviewSnapshot { .. } => Some("preview".to_string()),
        Event::JobUpdated { job } => Some(format!("job:{}", job.id.0)),
        Event::SaveState { state } => Some(format!("save:{}", state.key.0)),
        _ => None,
    }
}

fn coalesce_backlog(events: Vec<EventEnvelope>) -> Vec<EventEnvelope> {
    if events.len() <= COALESCE_AFTER {
        return events;
    }
    let mut newest: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (index, event) in events.iter().enumerate() {
        if let Some(key) = coalescible_key(event) {
            newest.insert(key, index);
        }
    }
    events
        .into_iter()
        .enumerate()
        .filter(|(index, event)| match coalescible_key(event) {
            Some(key) => newest.get(&key) == Some(index),
            None => true,
        })
        .map(|(_, event)| event)
        .collect()
}

#[derive(Clone)]
pub struct AppState {
    pub tasks: Arc<TaskRegistry>,
    pub migration_status: Arc<Mutex<MigrationStatus>>,
    library: Arc<Mutex<LibrarySnapshot>>,
    discovery: Arc<Mutex<DiscoveryService>>,
    preview_store: Arc<Mutex<PreviewAssetStore>>,
    preview_session: Arc<Mutex<Option<PreviewSession>>>,
    preview_seeds: Arc<Mutex<Vec<PreviewSeed>>>,
    preview_tasks: Arc<Mutex<Vec<String>>>,
    preview_completions: Arc<Mutex<Option<std::sync::mpsc::Sender<PreviewCompletion>>>>,
    preview_cancelled: Arc<AtomicBool>,
    preview_helper: Arc<Mutex<Option<PathBuf>>>,
    preview_ffmpeg: Arc<Mutex<Option<PathBuf>>>,
    discover: Arc<Mutex<Option<DiscoverMode>>>,
    discover_seeds: Arc<Mutex<Vec<PreviewSeed>>>,
    discover_tasks: Arc<Mutex<Vec<String>>>,
    discover_completions: Arc<Mutex<Option<std::sync::mpsc::Sender<PreviewCompletion>>>>,
    save_in_flight: Arc<Mutex<std::collections::HashSet<TrackId>>>,
    pending_download_saves: Arc<Mutex<BTreeMap<String, (TrackId, PlaylistId, PathBuf)>>>,
    roots: Arc<Mutex<Vec<PathBuf>>>,
    root_statuses: Arc<Mutex<Vec<RootStatus>>>,
    events: Arc<Mutex<Vec<EventEnvelope>>>,
    event_draining: Arc<AtomicBool>,
    event_in_flight: Arc<Mutex<usize>>,
    next_event: Arc<AtomicU64>,
    next_delivery_error: Arc<AtomicU64>,
    next_publish: Arc<AtomicU64>,
    next_generation: Arc<AtomicU64>,
    allocated_events: Arc<Mutex<BTreeSet<u64>>>,
    event_sink:
        Arc<Mutex<Option<StdArc<dyn Fn(EventEnvelope) -> Result<(), String> + Send + Sync>>>>,
    publication: Arc<Mutex<()>>,
    unpublished: Arc<Mutex<BTreeMap<u64, EventEnvelope>>>,
    skipped_publications: Arc<Mutex<BTreeSet<u64>>>,
    admission: Arc<Mutex<()>>,
    responsive_admission: Arc<RwLock<()>>,
    latest_snapshot: Arc<Mutex<Option<EventEnvelope>>>,
    latest_control: Arc<Mutex<Option<EventEnvelope>>>,
    replayed_events: Arc<Mutex<BTreeSet<String>>>,
    /// Highest queue revision already shipped to the webview. Playback
    /// snapshots omit the queue while it matches, so a heartbeating or
    /// pausing player does not re-send a multi-thousand-id array.
    queue_revision_published: Arc<AtomicU64>,
    event_pump_started: Arc<AtomicBool>,
    event_retry_stopped: Arc<AtomicBool>,
    shutdown_result: Arc<Mutex<Option<ShutdownReport>>>,
    delivery_failure: Arc<Mutex<Option<ContractError>>>,
    supervisor: Arc<Supervisor>,
    downloads: Arc<DownloadCoordinator>,
    media_download_admission: Arc<Mutex<()>>,
    playlist_sync_active: Arc<AtomicBool>,
    download_requests: Arc<Mutex<BTreeMap<String, (PathBuf, PathBuf, String)>>>,
    bundle_helper: Arc<Mutex<Option<PathBuf>>>,
    video_root: Arc<Mutex<Option<PathBuf>>>,
    video_stager: Arc<Mutex<Option<crate::video::staging::VideoStage>>>,    video_current: Arc<Mutex<Option<crate::contracts::events::VideoState>>>,
    video_cancel: Arc<Mutex<Arc<AtomicBool>>>,
    video_helper: Arc<Mutex<Option<PathBuf>>>,
    video_ffmpeg_dir: Arc<Mutex<Option<PathBuf>>>,
    provider_metadata: Arc<Mutex<BTreeMap<PathBuf, TrackMetadata>>>,
    track_paths: Arc<Mutex<BTreeMap<TrackId, PathBuf>>>,
    artwork: Arc<TrackArtwork>,
    artwork_search: Arc<ArtworkSearchService>,
    current_track: Arc<Mutex<Option<TrackId>>>,
    playback: Arc<Mutex<QueueState>>,
    play_statistics: Arc<Mutex<crate::playback::statistics::PlayStatistics>>,
    /// Listening counts changed since the last durable write. Persistence and
    /// the O(history) statistics event are coalesced off the playback path:
    /// saving the whole file per track start cost 26-62 ms of fsyncs and, under
    /// rapid skipping, made concurrent saves fight over the writer lock.
    stats_dirty: Arc<AtomicBool>,
    stats_flush_requested: Arc<AtomicBool>,
    stats_last_persist: Arc<Mutex<std::time::Instant>>,
    clock: Arc<Mutex<Option<PlaybackClock>>>,
    recovery: Arc<Mutex<FailureRecovery>>,
    favorites: Arc<Mutex<Favorites>>,
    recent: Arc<Mutex<Vec<TrackId>>>,
    scan: Arc<Mutex<ScanState>>,
    playback_status: Arc<Mutex<crate::contracts::types::PlaybackStatus>>,
    /// Serializes ownership changes with heartbeat commits. Decode work stays
    /// outside this lock; only the short queue/audio state transition is held.
    #[cfg(target_os = "macos")]
    playback_owner: Arc<Mutex<u64>>,
    audio: Arc<Mutex<Box<dyn AudioBackend + Send>>>,
    /// True while a load task is opening a file / spawning its decoder.
    audio_load_in_flight: Arc<AtomicBool>,
    /// When the newest playback selection was committed. Skip bursts wait for
    /// this to go quiet so stored I/O is spent on one track, not five.
    last_selection_at: Arc<Mutex<std::time::Instant>>,
    /// Master volume shared with the output callback. A mute must not wait
    /// behind a slow producer shutdown or track handoff on the audio mutex.
    volume: Arc<AtomicU32>,
    /// Stall watchdog for the macOS heartbeat: `Some((last_position, ticks))`
    /// while status is Playing and the backend position has stopped advancing.
    /// A silent cpal stream death (device switch) freezes `played_frames`
    /// without any error callback; without this watchdog the track sat frozen
    /// forever and play/pause clicks appeared to do nothing.
    #[cfg(target_os = "macos")]
    playback_stall: Arc<Mutex<Option<(std::time::Duration, u32)>>>,
    /// True while the song page (the only place a video is shown) is on
    /// screen. Auto-staging and the successor prefetch run only then: the
    /// bundled yt-dlp needs seconds to start, so staging videos while the user
    /// browses the library saturated the machine and stalled playback.
    video_surface_active: Arc<AtomicBool>,
    /// Song-page video mode (persisted in `.luno_config.json`). When true the
    /// backend auto-stages the playing track's music video and sequentially
    /// pre-downloads the next five queue videos so each handoff is instant.
    video_mode_enabled: Arc<Mutex<bool>>,
    /// Serializes video-mode prefetch passes: one loop at a time.
    video_prefetch_running: Arc<Mutex<bool>>,
    /// TrackIds with a live staging worker. The song-page effect and the
    /// video-mode auto-stager can both fire for the same track within
    /// milliseconds; without this dedupe two workers race through the same
    /// multi-second search and each publishes over the other.
    video_staging_inflight: Arc<Mutex<std::collections::HashSet<TrackId>>>,
    /// Live download percentage for the CURRENT track's staging worker.
    video_download_progress: Arc<crate::video::runtime::VideoProgress>,
    /// Cancellation for the CURRENT prefetch pass. Replaced on every kick;
    /// a stale flag means the pass was superseded and must stop.
    video_prefetch_cancel: Arc<Mutex<Arc<AtomicBool>>>,
    /// Serializes BACKGROUND heavy video work — next-track prefetch downloads
    /// and the quality-upgrade transcode — so only one of them ever competes
    /// with playback for disk/CPU/network. Interactive current-track staging
    /// (the small quick-tier pull) is deliberately NOT gated by it. Acquire
    /// via polling `try_lock` with cancellation checkpoints, never `.lock()`.
    video_heavy_work: Arc<Mutex<()>>,
    /// Set while the audible track has published its quick tier and is waiting
    /// for its high-quality replacement. Speculative successor downloads yield
    /// before taking `video_heavy_work`, so a five-item recommendation window
    /// cannot delay the current track's upgrade.
    video_upgrade_waiting: Arc<AtomicBool>,
    /// Runtime home captured at load time so backend-side setting changes can
    /// persist immediately without an extra IPC round-trip.
    settings_home: Arc<Mutex<Option<PathBuf>>>,
    /// Browser selected for account-only YouTube playlist enumeration. Only
    /// the browser name is persisted; yt-dlp reads cookies from its profile.
    youtube_cookies_browser: Arc<Mutex<Option<String>>>,
    /// Settings ▸ Playback "media keys" toggle, mirrored here so hardware
    /// key handlers can check it cheaply on every press. Defaults to TRUE —
    /// Luno must own the media keys unless the user opts out.
    pub media_keys_enabled: Arc<AtomicBool>,
    /// Cached (title, artist, album) for the Now Playing center. Updated only
    /// when a track actually starts, so the audio-lock-held heartbeat path can
    /// publish now-playing state without taking the library lock.
    #[cfg(target_os = "macos")]
    now_playing_track: Arc<Mutex<Option<(String, String, String)>>>,
}

type ScanWork = Arc<dyn Fn(&[PathBuf], CancellationToken) -> ScanOutcome + Send + Sync>;

struct ScanState {
    active: bool,
    pending: Option<ScanWork>,
}

struct VideoUpgradeWaitGuard(Arc<AtomicBool>);

impl Drop for VideoUpgradeWaitGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct PlaylistSyncGuard(Arc<AtomicBool>);

impl Drop for PlaylistSyncGuard {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

/// Whether a FINISHING staging worker may publish its result into the shared
/// video slot. Ownership rules (unit-tested):
/// - empty slot → always yes;
/// - slot already shows THIS worker's track → yes (its Loading placeholder);
/// - a NEWER claim (higher generation) for another track → NO: overwriting it
///   stranded the UI on stale results and made real ones vanish.
pub fn completion_may_publish(
    current: Option<&crate::contracts::events::VideoState>,
    worker_track_id: &TrackId,
    worker_generation: u64,
) -> bool {
    match current {
        None => true,
        Some(video) => {
            video.track_id.as_ref() == Some(worker_track_id)
                || video.generation.0 <= worker_generation
        }
    }
}

/// Recover a STALE or COLLISION-FLIPPED track id so a visible row can never
/// hard-fail with "track is not available locally".
///
/// Track ids are `metadata:<key>:<duration>` (or `provider:…`), and files
/// whose metadata cannot distinguish them append a `#<8-hex path hash>`.
/// A fresh scan still chooses the first unsuffixed copy by scan order, but
/// subsequent scans retain IDs for existing paths. When a stale requested ID
/// misses but another ID sharing its base exists, play that file instead of
/// rejecting:
/// - exact base present → use it (the canonical copy won a rescan);
/// - exactly ONE suffixed sibling → use it (the clicked row gained a
///   discriminator);
/// - zero or several siblings → still fail (ambiguous).
pub fn heal_track_id(
    candidates: &std::collections::BTreeMap<TrackId, PathBuf>,
    requested: &TrackId,
) -> Option<TrackId> {
    let base = requested.0.split('#').next()?.to_string();
    if base.is_empty() { return None; }
    let base_id = TrackId(base.clone());
    if candidates.contains_key(&base_id) { return Some(base_id); }
    let matches: Vec<&TrackId> = candidates.keys().filter(|id| id.0.split('#').next() == Some(base.as_str())).collect();
    if matches.len() == 1 { return Some(matches[0].clone()); }
    None
}

fn track_id_matches_path_candidate(existing: &TrackId, candidate: &TrackId, path: &Path) -> bool {
    if existing == candidate {
        return true;
    }
    let path_id = format!(
        "{}#{}",
        candidate.0,
        crate::domain::identity::path_discriminator(path)
    );
    existing.0 == path_id
        || existing
            .0
            .strip_prefix(&path_id)
            .and_then(|suffix| suffix.strip_prefix('-'))
            .is_some_and(|suffix| {
                !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit())
            })
}

/// How many UPCOMING context tracks get a quick-tier video pre-download (the
/// audible track is always included on top of this).
/// Auto-staging waits for the selection to settle so a skip burst never
/// launches a yt-dlp search/download for tracks the user is flying past.
const VIDEO_AUTO_STAGE_SETTLE: Duration = Duration::from_millis(700);
pub const VIDEO_PREFETCH_DEPTH: usize = 5;
/// Long-form uploads (mixes, live sets) stay on the viewable quick tier: a
/// 51-minute 1080p upgrade is ~1.7 GB and shares the single download worker
/// with the video the user is waiting on. Upgrading a video nobody watches
/// frame-by-frame is not worth minutes of background transfer.
const VIDEO_UPGRADE_MAX_DURATION_MS: u64 = 15 * 60 * 1000;

/// Whether the background 1080p replacement should run for a staged video.
/// Unknown duration keeps the existing behaviour (upgrade).
fn video_should_upgrade(duration_ms: Option<u64>) -> bool {
    duration_ms.is_none_or(|duration| duration <= VIDEO_UPGRADE_MAX_DURATION_MS)
}

/// Task-registry pressure at which video staging DEFERS instead of spawning
/// (registry cap is 32; keeping slots free guarantees playback-load,
/// heartbeat, scan and discovery tasks never starve behind media work).
pub const VIDEO_STAGE_PRESSURE_LIMIT: usize = 24;

/// Give each admitted attempt an isolated home and keep it outside the library.
/// Generation prevents a duplicate/retried job ID from sharing a live worker's files.
fn download_worker_home(root: &Path, job_id: &str, generation: u64) -> PathBuf {
    let mut root_hash = DefaultHasher::new();
    root.hash(&mut root_hash);
    let mut job_hash = DefaultHasher::new();
    (job_id, generation).hash(&mut job_hash);
    std::env::temp_dir()
        .join(crate::download::workflows::WORKER_HOME_DIR)
        .join(format!("{:016x}", root_hash.finish()))
        .join(format!("{:016x}", job_hash.finish()))
}

/// How long a current-track worker may wait for the staging store. Speculative
/// work is cancellable and uses cloned store handles, so a longer wait means a
/// broken owner; the worker settles its Loading slot instead of orphaning it.
pub const VIDEO_STAGE_WAIT_CAP_SECS: u64 = 15;

/// Pure plan builder for one pipeline pass: the CURRENT track first (its
/// staging publishes UI events), then up to `depth` upcoming queue ids in
/// order. With no current index, the first `depth` queue entries are the
/// plan. Unit-tested.
pub fn prefetch_plan(queue: &[TrackId], current_index: Option<usize>, depth: usize) -> Vec<TrackId> {
    let mut plan: Vec<TrackId> = Vec::new();
    match current_index {
        Some(index) => {
            if let Some(id) = queue.get(index) { plan.push(id.clone()); }
            plan.extend(queue.iter().skip(index + 1).take(depth).cloned());
        }
        None => plan.extend(queue.iter().take(depth).cloned()),
    }
    plan
}

/// Video plan for the audible identity and its authoritative successors.
/// Focused preview keeps a recommendation outside the physical queue, so its
/// first entry is the audible overlay followed by physical successors.
pub fn audible_video_plan(
    queue: &[TrackId],
    current_index: Option<usize>,
    audible: Option<TrackId>,
    focused_preview: bool,
    depth: usize,
) -> Vec<TrackId> {
    if !focused_preview {
        return prefetch_plan(queue, current_index, depth);
    }
    let mut plan = Vec::new();
    if let Some(audible) = audible { plan.push(audible); }
    if let Some(index) = current_index {
        plan.extend(queue.iter().skip(index.saturating_add(1)).take(depth).cloned());
    }
    plan
}

/// Resolve the song whose video request is intended during async playback
/// transitions. Discover follows its projected queue; focused previews own
/// their temporary current item; regular playback follows the selected queue
/// row before falling back to the last confirmed audible identity.
pub fn selected_video_target(
    discover_active: bool,
    discover_selected: Option<TrackId>,
    focused_preview_selected: Option<TrackId>,
    queue_selected: Option<TrackId>,
    last_audible: Option<TrackId>,
) -> Option<TrackId> {
    if discover_active {
        queue_selected.or(discover_selected).or(last_audible)
    } else {
        focused_preview_selected.or(queue_selected).or(last_audible)
    }
}

/// Video plan for an initial recommendation prefetch window. The audible
/// library item remains first so its quick stage and quality upgrade retain
/// admission priority; recommendation ids follow in their temporary-window
/// order even though they are outside the physical playback queue.
pub fn recommendation_video_plan(audible: Option<TrackId>, recommendations: &[TrackId]) -> Vec<TrackId> {
    let mut plan = Vec::with_capacity(recommendations.len() + usize::from(audible.is_some()));
    if let Some(audible) = audible {
        plan.push(audible);
    }
    for recommendation in recommendations {
        if !plan.contains(recommendation) {
            plan.push(recommendation.clone());
        }
    }
    plan
}

impl AppState {
    pub fn new(task_limit: usize) -> Self {
        Self::with_preview_store(
            PreviewAssetStore::new().unwrap_or_else(|_| {
                PreviewAssetStore::at(std::env::temp_dir().join("luno_previews"))
                    .expect("temporary preview store")
            }),
            task_limit,
        )
    }

    /// Constructor with a caller-owned preview store.  Tests and embedders
    /// use this to isolate preview assets instead of the HOME default.
    pub fn with_preview_store(preview_store: PreviewAssetStore, task_limit: usize) -> Self {
        // Tests always start silent: the harness must never emit audio through
        // real speakers (a shuffle regression once blasted 30 s tones). The
        // persisted volume seeds production on every platform.
        let volume = Arc::new(AtomicU32::new(if cfg!(test) { 0.0f32.to_bits() } else { 1.0f32.to_bits() }));
        let track_paths: Arc<Mutex<BTreeMap<TrackId, PathBuf>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let artwork_resolver = {
            let track_paths = track_paths.clone();
            move |track_id: &str| {
                track_paths
                    .lock()
                    .ok()
                    .and_then(|paths| paths.get(&TrackId(track_id.to_string())).cloned())
            }
        };
        Self {
            tasks: Arc::new(TaskRegistry::new(task_limit)),
            migration_status: Arc::new(Mutex::new(MigrationStatus::NotRun)),
            library: Arc::new(Mutex::new(LibrarySnapshot {
                version: CONTRACT_VERSION,
                generation: Generation(0),
                tracks: Vec::new(),
                playlists: Vec::new(),
            })),
            discovery: Arc::new(Mutex::new(DiscoveryService::new())),
            preview_store: Arc::new(Mutex::new(preview_store)),
            preview_session: Arc::new(Mutex::new(None)),
            preview_seeds: Arc::new(Mutex::new(Vec::new())),
            preview_tasks: Arc::new(Mutex::new(Vec::new())),
            preview_completions: Arc::new(Mutex::new(None)),
            preview_cancelled: Arc::new(AtomicBool::new(false)),
            preview_helper: Arc::new(Mutex::new(None)),
            preview_ffmpeg: Arc::new(Mutex::new(None)),
            discover: Arc::new(Mutex::new(None)),
            discover_seeds: Arc::new(Mutex::new(Vec::new())),
            discover_tasks: Arc::new(Mutex::new(Vec::new())),
            discover_completions: Arc::new(Mutex::new(None)),
            save_in_flight: Arc::new(Mutex::new(std::collections::HashSet::new())),
            pending_download_saves: Arc::new(Mutex::new(BTreeMap::new())),
            roots: Arc::new(Mutex::new(Vec::new())),
            root_statuses: Arc::new(Mutex::new(Vec::new())),
            events: Arc::new(Mutex::new(Vec::new())),
            event_draining: Arc::new(AtomicBool::new(false)),
            event_in_flight: Arc::new(Mutex::new(0)),
            next_event: Arc::new(AtomicU64::new(0)),
            next_delivery_error: Arc::new(AtomicU64::new(0)),
            next_publish: Arc::new(AtomicU64::new(1)),
            next_generation: Arc::new(AtomicU64::new(0)),
            allocated_events: Arc::new(Mutex::new(BTreeSet::new())),
            event_sink: Arc::new(Mutex::new(None)),
            publication: Arc::new(Mutex::new(())),
            unpublished: Arc::new(Mutex::new(BTreeMap::new())),
            skipped_publications: Arc::new(Mutex::new(BTreeSet::new())),
            admission: Arc::new(Mutex::new(())),
            responsive_admission: Arc::new(RwLock::new(())),
            latest_snapshot: Arc::new(Mutex::new(None)),
            latest_control: Arc::new(Mutex::new(None)),
            replayed_events: Arc::new(Mutex::new(BTreeSet::new())),
            queue_revision_published: Arc::new(AtomicU64::new(0)),
            event_pump_started: Arc::new(AtomicBool::new(false)),
            event_retry_stopped: Arc::new(AtomicBool::new(false)),
            shutdown_result: Arc::new(Mutex::new(None)),
            delivery_failure: Arc::new(Mutex::new(None)),
            supervisor: Arc::new(Supervisor::new(ProcessRegistry::new())),
            downloads: Arc::new(DownloadCoordinator::new()),
            media_download_admission: Arc::new(Mutex::new(())),
            playlist_sync_active: Arc::new(AtomicBool::new(false)),
            download_requests: Arc::new(Mutex::new(BTreeMap::new())),
            bundle_helper: Arc::new(Mutex::new(None)),
            video_root: Arc::new(Mutex::new(None)),
            video_stager: Arc::new(Mutex::new(None)),
            video_current: Arc::new(Mutex::new(None)),
            video_cancel: Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))),
            video_helper: Arc::new(Mutex::new(None)),
            video_ffmpeg_dir: Arc::new(Mutex::new(None)),
            provider_metadata: Arc::new(Mutex::new(BTreeMap::new())),
            track_paths: track_paths.clone(),
            artwork: Arc::new(TrackArtwork::new(artwork_resolver)),
            artwork_search: Arc::new(ArtworkSearchService::default()),
            current_track: Arc::new(Mutex::new(None)),
            playback: Arc::new(Mutex::new(QueueState::new())),
            play_statistics: Arc::new(Mutex::new(crate::playback::statistics::PlayStatistics::default())),
            stats_dirty: Arc::new(AtomicBool::new(false)),
            stats_flush_requested: Arc::new(AtomicBool::new(false)),
            stats_last_persist: Arc::new(Mutex::new(std::time::Instant::now() - STATS_PERSIST_INTERVAL)),
            clock: Arc::new(Mutex::new(None)),
            recovery: Arc::new(Mutex::new(FailureRecovery::new())),
            favorites: Arc::new(Mutex::new(Favorites::default())),
            recent: Arc::new(Mutex::new(Vec::new())),
            scan: Arc::new(Mutex::new(ScanState {
                active: false,
                pending: None,
            })),
            playback_status: Arc::new(Mutex::new(crate::contracts::types::PlaybackStatus::Stopped)),
            #[cfg(target_os = "macos")]
            playback_owner: Arc::new(Mutex::new(0)),
            audio_load_in_flight: Arc::new(AtomicBool::new(false)),
            last_selection_at: Arc::new(Mutex::new(std::time::Instant::now() - SELECTION_BURST_WINDOW)),
            audio: Arc::new(Mutex::new({
                #[cfg(test)]
                { Box::new(FakeBackend::new()) as Box<dyn AudioBackend + Send> }
                #[cfg(not(test))]
                { Box::new(CpalSymphoniaBackend::with_volume(volume.clone())) as Box<dyn AudioBackend + Send> }
            })),
            // TESTS ARE ALWAYS SILENT: the harness initializes volume to 0 so
            // no unit test can ever emit audio through real speakers (a
            // shuffle regression test once blasted 30 s tones at full
            // volume). Production still seeds from persisted settings.
            volume,
            #[cfg(target_os = "macos")]
            playback_stall: Arc::new(Mutex::new(None)),
            video_surface_active: Arc::new(AtomicBool::new(false)),
            video_mode_enabled: Arc::new(Mutex::new(false)),
            video_prefetch_running: Arc::new(Mutex::new(false)),
            video_staging_inflight: Arc::new(Mutex::new(std::collections::HashSet::new())),
            video_download_progress: Arc::new(crate::video::runtime::VideoProgress::new()),
            video_prefetch_cancel: Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))),
            video_heavy_work: Arc::new(Mutex::new(())),
            video_upgrade_waiting: Arc::new(AtomicBool::new(false)),
            settings_home: Arc::new(Mutex::new(None)),
            youtube_cookies_browser: Arc::new(Mutex::new(None)),
            media_keys_enabled: Arc::new(AtomicBool::new(true)),
            #[cfg(target_os = "macos")]
            now_playing_track: Arc::new(Mutex::new(None)),
        }
    }
    pub fn library(&self) -> LibrarySnapshot {
        self.library.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Lazily extracted embedded artwork for a library track, as a `data:`
    /// URL. Returns `Ok(None)` for tracks outside the current snapshot or
    /// without embedded art; extraction failures are silent by design.
    pub fn track_artwork(&self, track_id: &str) -> Result<Option<String>, String> {
        Ok(self.artwork.artwork(track_id))
    }

    /// Raw display artwork (no base64) for in-process renderers. macOS-only
    /// until the embedded-art extractor covers the other platforms (P2.3/P5).
    #[cfg(target_os = "macos")]
    pub fn track_artwork_image(
        &self,
        track_id: &str,
        dim: u32,
    ) -> Option<crate::library::artwork::ArtworkImage> {
        self.artwork.artwork_image(track_id, dim)
    }

    pub fn set_artwork_cache_directory(&self, path: PathBuf) -> Result<(), String> {
        self.artwork.set_cache_directory(path)
    }

    /// Returns current library ids that have no readable embedded picture.
    /// The scan avoids constructing webview data URLs and caps untrusted IPC
    /// input before touching the filesystem.
    pub fn missing_artwork_tracks(&self, track_ids: &[String]) -> Result<Vec<String>, String> {
        if track_ids.len() > 100_000 {
            return Err("The artwork scan selection is too large.".into());
        }
        let existing = self.library().tracks.into_iter().map(|track| track.id).collect::<std::collections::HashSet<_>>();
        let paths = {
            let paths = self.track_paths.lock().unwrap_or_else(|error| error.into_inner());
            let mut seen = std::collections::HashSet::new();
            track_ids
                .iter()
                .filter_map(|raw_id| {
                    let id = TrackId(raw_id.clone());
                    if !seen.insert(id.clone()) || !existing.contains(&id) {
                        return None;
                    }
                    paths.get(&id).map(|path| (raw_id.clone(), path.clone()))
                })
                .collect::<Vec<_>>()
        };
        let missing = paths
            .into_iter()
            .filter_map(|(track_id, path)| {
                (!crate::library::artwork::has_embedded_artwork(&path)).then_some(track_id)
            })
            .collect();
        Ok(missing)
    }

    /// Searches the selected artwork provider for a user-selected track.
    /// Network work is called from Tauri's blocking worker command.
    pub fn search_artwork_candidates(
        &self,
        track_id: &str,
        source: &str,
    ) -> Result<Vec<ArtworkCandidate>, String> {
        let id = TrackId(track_id.to_owned());
        let track = self
            .library()
            .tracks
            .into_iter()
            .find(|track| track.id == id)
            .ok_or_else(|| "That song is no longer in the library.".to_string())?;
        let artist = track.artist.as_deref().unwrap_or("");
        if !self
            .track_paths
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&id)
        {
            return Err("That song is no longer available on disk.".into());
        }
        match source {
            "musicbrainz" => self.artwork_search.search(
                track_id,
                &track.title,
                artist,
                track.album.as_deref(),
            ),
            "youtube" => {
                let ytdlp_fallback = self.artwork_ytdlp_fallback();
                self.artwork_search.search_youtube(
                    track_id,
                    &track.title,
                    artist,
                    ytdlp_fallback.as_deref(),
                )
            }
            _ => Err("Choose MusicBrainz or YouTube as the artwork search source.".into()),
        }
    }

    /// Searches YouTube with terms edited by the user for an alternate
    /// thumbnail. Search results remain staged until explicitly applied.
    pub fn search_youtube_artwork_candidates(
        &self,
        track_id: &str,
        query: &str,
    ) -> Result<Vec<ArtworkCandidate>, String> {
        let id = TrackId(track_id.to_owned());
        let track_exists = self.library().tracks.iter().any(|track| track.id == id);
        if !track_exists {
            return Err("That song is no longer in the library.".into());
        }
        if !self
            .track_paths
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&id)
        {
            return Err("That song is no longer available on disk.".into());
        }
        let ytdlp_fallback = self.artwork_ytdlp_fallback();
        self.artwork_search
            .search_youtube_manually(track_id, query, ytdlp_fallback.as_deref())
    }

    fn artwork_ytdlp_fallback(&self) -> Option<PathBuf> {
        let helper = self
            .bundle_helper
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()?;
        let managed_dir = helper.parent().map(PathBuf::from);
        crate::process::executables::discover(
            crate::process::executables::ExecutableKind::YtDlp,
            managed_dir.as_deref(),
        )
        .ok()
    }

    /// Applies one review-selected candidate to the staged local audio file.
    /// The candidate token is bound to its track and expires after ten minutes.
    pub fn apply_artwork_candidate(&self, track_id: &str, candidate_id: &str) -> Result<(), String> {
        let id = TrackId(track_id.to_owned());
        let path = self.track_paths.lock().unwrap_or_else(|error| error.into_inner()).get(&id).cloned()
            .ok_or_else(|| "That song is no longer available on disk.".to_string())?;
        if !self.library().tracks.iter().any(|track| track.id == id) {
            return Err("That song is no longer in the library.".into());
        }
        let artwork = self.artwork_search.candidate(track_id, candidate_id)?;
        crate::library::artwork::apply_embedded_artwork(&path, &artwork.bytes, artwork.mime)?;
        self.artwork_search.forget_candidate(candidate_id);
        self.artwork.invalidate(track_id);
        Ok(())
    }

    /// Reads a local file's container duration for the visible library row.
    /// The Tauri command runs this method on a blocking worker; failure to
    /// probe an unsupported or unavailable file simply leaves its duration unknown.
    pub fn track_duration(&self, track_id: &str) -> Option<u64> {
        let path = self.track_paths.lock().unwrap_or_else(|e| e.into_inner())
            .get(&TrackId(track_id.to_owned()))?.clone();
        #[cfg(target_os = "macos")]
        {
            return crate::playback::backend_adapter::CpalSymphoniaBackend::probe_duration(&path)
                .ok()
                .flatten()
                .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            None
        }
    }

    /// Installs the app-lifetime video store + helper binaries. Called once
    /// from Tauri setup; the store lives OUTSIDE the music library root.
    pub fn set_video_runtime(&self, root: PathBuf, ytdlp: Option<PathBuf>, ffmpeg_dir: Option<PathBuf>) {
        let library_root = self.roots.lock().unwrap_or_else(|e| e.into_inner()).first().cloned();
        match crate::video::staging::VideoStage::at(&root, library_root.as_deref()) {
            Ok(stager) => { *self.video_stager.lock().unwrap_or_else(|e| e.into_inner()) = Some(stager); }
            Err(error) => { eprintln!("video storage unavailable at {}: {error:?}", root.display()); }
        }
        *self.video_root.lock().unwrap_or_else(|e| e.into_inner()) = Some(root.clone());
        *self.video_helper.lock().unwrap_or_else(|e| e.into_inner()) = ytdlp.clone();
        *self.video_ffmpeg_dir.lock().unwrap_or_else(|e| e.into_inner()) = ffmpeg_dir.clone();
        eprintln!("[luno-video] runtime ready: store={} yt-dlp={:?} ffmpeg-dir={:?}", root.display(), ytdlp, ffmpeg_dir);
    }

    /// The configured video store root, used by the `luno-video` stream
    /// protocol handler to contain every served path. `None` before setup.
    pub fn video_root_dir(&self) -> Option<PathBuf> {
        self.video_root.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn publish_video_state(&self) {
        if let Some(video) = self.video_current.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            let generation = video.generation;
            self.publish(self.event(generation, Event::VideoState { state: video }));
        }
    }

    /// Resolve this worker's Loading promise when it cannot continue. The
    /// identity check prevents an old cancellation from overwriting a newer
    /// track's slot.
    fn settle_video_loading(&self, track_id: &TrackId, generation: u64) {
        let changed = {
            let mut current = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
            let owns_loading = current.as_ref().is_some_and(|video| {
                video.track_id.as_ref() == Some(track_id)
                    && video.generation.0 == generation
                    && matches!(video.status, crate::contracts::events::VideoStatus::Loading)
            });
            if owns_loading {
                *current = Some(crate::contracts::events::VideoState {
                    track_id: Some(track_id.clone()),
                    source_url: None,
                    staged_path: None,
                    status: crate::contracts::events::VideoStatus::Unavailable,
                    position_ms: 0,
                    download_progress: None,
                    revision: None,
                    fullscreen: false,
                    generation: Generation(generation),
                });
            }
            owns_loading
        };
        if changed { self.publish_video_state(); }
    }

    fn video_snapshot_json(&self) -> Value {
        match self.video_current.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(video) => crate::video::runtime::video_state_json(&video),
            None => serde_json::json!({
                "track_id": null, "source_url": null, "staged_path": null,
                "status": "not_checked", "position_ms": 0, "fullscreen": false,
                "generation": 0,
            }),
        }
    }

    /// VideoSource/VideoStage entry point: fast-path an already-staged track,
    /// otherwise publish `loading` and spawn the resolve+download worker.
    fn video_stage_track(&self, track_id: TrackId) -> Result<Value, ContractError> {
        // Manual/UI requests own the download worker and may abort speculative
        // successor work; the pipeline's own current-item pass must not cancel
        // itself (see `video_stage_track_inner`).
        self.video_stage_track_inner(track_id, true)
    }

    /// `preempt_background` is false only for the prefetch pass staging the
    /// audible item it is coordinating — that pass must keep running.
    fn video_stage_track_inner(&self, track_id: TrackId, preempt_background: bool) -> Result<Value, ContractError> {
        {
            let current = self.video_current.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(video) = current {
                if video.track_id.as_ref() == Some(&track_id)
                    && matches!(video.status, crate::contracts::events::VideoStatus::Ready | crate::contracts::events::VideoStatus::Playing | crate::contracts::events::VideoStatus::Paused)
                {
                    return Ok(crate::video::runtime::video_state_json(&video));
                }
            }
        }
        // A live request already owns this track's Loading state. Coalesce
        // before helper/admission checks so later polls cannot turn a valid
        // paused download into a false Busy failure as the task registry fills.
        if self.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(&track_id) {
            return Ok(self.video_snapshot_json());
        }
        let helper = self.video_helper.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| ContractError {
            code: ErrorCode::Unavailable,
            message: "video search is unavailable until the download helper is configured".into(),
            retryable: false,
        })?;
        // Pressure rejection happens BEFORE publishing Loading. A Loading
        // state is a promise that an inflight worker owns it; returning a
        // placeholder without a worker is how the permanent spinner formed.
        if self.tasks.active_count() >= VIDEO_STAGE_PRESSURE_LIMIT {
            // Close the race where another request acquired the inflight slot
            // after the early coalescing check but before this capacity read.
            if self.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(&track_id) {
                return Ok(self.video_snapshot_json());
            }
            let corpse_generation = self.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|video| {
                let corpse = video.track_id.as_ref() == Some(&track_id)
                    && matches!(video.status, crate::contracts::events::VideoStatus::Loading)
                    && !self.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(&track_id);
                corpse.then_some(video.generation.0)
            });
            if let Some(generation) = corpse_generation {
                self.settle_video_loading(&track_id, generation);
            }
            eprintln!("[luno-video] runtime pressure high ({} tasks); deferring stage for {track_id:?}", self.tasks.active_count());
            return Err(ContractError {
                code: ErrorCode::Busy,
                message: "video staging is busy; try again shortly".into(),
                retryable: true,
            });
        }
        let (artist, title, duration_ms) = {
            let snapshot = self.library();
            let track = snapshot.tracks.iter().find(|track| track.id == track_id);
            match track {
                Some(track) => (track.artist.clone(), track.title.clone(), track.duration_ms),
                None => match self.seed_for(&track_id.0) {
                    Some(seed) => (Some(seed.artist), seed.title, None),
                    None => return Err(ContractError { code: ErrorCode::NotFound, message: "track metadata is unavailable".into(), retryable: false }),
                },
            }
        };
        let upgrade_worthwhile = video_should_upgrade(duration_ms);
        eprintln!("[luno-video] stage request {track_id:?} artist={artist:?} title={title:?}");
        // Dedupe concurrent kicks for the SAME track: whoever is already
        // staging it will publish Loading → Ready/Unavailable; piling a second
        // worker on just re-runs the search and races the publication.
        {
            let mut inflight = self.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner());
            if !inflight.insert(track_id.clone()) {
                eprintln!("[luno-video] stage request {track_id:?} already in flight; coalescing");
                return Ok(self.video_snapshot_json());
            }
        }
        let generation = self.next_generation().0;
        // Cancel any in-flight staging for a previous track.
        self.video_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.video_cancel.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&cancel);
        *self.video_current.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::contracts::events::VideoState {
            track_id: Some(track_id.clone()),
            source_url: None,
            staged_path: None,
            status: crate::contracts::events::VideoStatus::Loading,
            position_ms: 0,
            download_progress: None,
            revision: None,
            fullscreen: false,
            generation: Generation(generation),
        });
        self.publish_video_state();
        if preempt_background {
            // PRIORITY (2026-11-24): the interactive video owns the single
            // yt-dlp worker. A successor prefetch already queued there is a
            // FUTURE song and must never delay the video the user is waiting
            // on — abort it now (the previous track's upgrade is already
            // cancelled by video_cancel above). Prefetch resumes once this
            // stage publishes.
            self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
            *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
        }

        let state = self.clone();
        // The worker gets its own copy of the id so a failed spawn below can
        // still resolve the Loading state we just published.
        let worker_track_id = track_id.clone();
        let progress = Arc::clone(&self.video_download_progress);
        progress.percent.store(0, Ordering::Release);
        progress.started.store(false, Ordering::Release);
        // Progress pump: while the download runs, fold the latest percentage
        // into the published Loading state every 500ms so the UI shows
        // "Downloading video… N%" instead of a static spinner. Exits when
        // this request is superseded or the worker finishes (flag reset).
        let pump_state = state.clone();
        let pump_cancel = Arc::clone(&cancel);
        let pump_progress = Arc::clone(&progress);
        let pump_track_id = worker_track_id.clone();
        let _pump = std::thread::Builder::new().name("luno-video-progress".into()).spawn(move || {
            let mut last_sent: Option<u8> = None;
            loop {
                // 150ms (not 500ms): YouTube's download phase can finish in
                // well under a second on fast links, so a coarse poll often
                // observed only the final value and the ring never showed a
                // real percentage.
                std::thread::sleep(std::time::Duration::from_millis(150));
                if pump_cancel.load(Ordering::Acquire) { break; }
                // Stop when the owning stage settles or another track takes
                // the slot. The old pump only stopped on cancellation, so one
                // sleeping thread leaked after EVERY successful video.
                let still_loading = pump_state.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    .is_some_and(|video| video.track_id.as_ref() == Some(&pump_track_id)
                        && matches!(video.status, crate::contracts::events::VideoStatus::Loading));
                if !still_loading { break; }
                if !pump_progress.started.load(Ordering::Acquire) { continue; }
                let percent = pump_progress.percent.load(Ordering::Acquire);
                if last_sent == Some(percent) { continue; }
                let mut changed = false;
                {
                    let mut current = pump_state.video_current.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(video) = current.as_mut() {
                        if video.track_id.as_ref() == Some(&pump_track_id)
                            && matches!(video.status, crate::contracts::events::VideoStatus::Loading)
                        {
                            video.download_progress = Some(percent);
                            changed = true;
                        }
                    }
                }
                if changed {
                    // Publish OUTSIDE the guard (deadlock rule).
                    pump_state.publish_video_state();
                    last_sent = Some(percent);
                }
            }
        }).ok();
        let spawned = self.submit(self.generation(format!("video-{generation}"), Generation(generation)), move |_token| {
            // CANCELLABLE BOUNDED WAIT (2026-08-25 revision): the original
            // blocking `.lock()` piled an UNCANCELLABLE thread per request and
            // starved the registry; the one-shot try_lock that replaced it
            // over-corrected — a deferred current track had no guaranteed
            // retrier, so videos took minutes. The balance: poll try_lock
            // every 100 ms until the store frees, the request is superseded
            // (cancel flag), shutdown, or the cap. Inflight dedupe keeps this
            // to ONE waiter per track regardless of poll/skip spam.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(VIDEO_STAGE_WAIT_CAP_SECS);
            let mut stager_guard = loop {
                if cancel.load(Ordering::Acquire) || state.is_closing() {
                    state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_track_id);
                    state.settle_video_loading(&worker_track_id, generation);
                    return;
                }
                match state.video_stager.try_lock() {
                    Ok(guard) => break guard,
                    Err(_) => {
                        if std::time::Instant::now() >= deadline {
                            state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_track_id);
                            state.settle_video_loading(&worker_track_id, generation);
                            eprintln!("[luno-video] store busy past {VIDEO_STAGE_WAIT_CAP_SECS}s cap; settled {worker_track_id:?}");
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
            };
            let outcome = match stager_guard.as_mut() {
                Some(stager) => match crate::video::runtime::stage_track(
                    &helper,
                    state.video_ffmpeg_dir.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
                    stager,
                    artist.as_deref(),
                    &title,
                    &cancel,
                    Some(&progress),
                ) {
                    Ok(outcome) => outcome,
                    Err(error) => crate::video::runtime::VideoOutcome::Unavailable(format!("video staging failed: {error:?}")),
                },
                // Never exit silently — an unpublished worker leaves the
                // UI stuck on "loading" forever.
                None => crate::video::runtime::VideoOutcome::Unavailable("video storage is unavailable".into()),
            };
            let next_status = match &outcome {
                crate::video::runtime::VideoOutcome::Staged { .. } => crate::contracts::events::VideoStatus::Ready,
                crate::video::runtime::VideoOutcome::Unavailable(_) => crate::contracts::events::VideoStatus::Unavailable,
            };
            let source_url = match &outcome {
                crate::video::runtime::VideoOutcome::Staged { source_url, .. } => Some(source_url.clone()),
                crate::video::runtime::VideoOutcome::Unavailable(_) => None,
            };
            let staged_path = match &outcome {
                crate::video::runtime::VideoOutcome::Staged { staged_path, .. } => Some(staged_path.display().to_string()),
                crate::video::runtime::VideoOutcome::Unavailable(_) => None,
            };
            let needs_upgrade = matches!(&outcome, crate::video::runtime::VideoOutcome::Staged { needs_upgrade: true, .. });
            let schedule_upgrade = needs_upgrade && upgrade_worthwhile;
            // A newer request superseded this one while we worked. If the
            // slot now belongs to a DIFFERENT track, that request owns the
            // UI — return silently. If OUR track is still published as
            // Loading, we MUST resolve it (Unavailable): a silent return left
            // the song page stuck on "Loading video preview..." forever even
            // though the file had finished downloading.
            let superseded_by_other = {
                let current = state.video_current.lock().unwrap_or_else(|e| e.into_inner());
                current.as_ref().map(|v| v.track_id.as_ref() != Some(&worker_track_id)).unwrap_or(false)
            };
            // This worker is finished either way — release the dedupe slot
            // before any exit path below.
            state.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_track_id);
            if cancel.load(Ordering::Acquire) {
                if !superseded_by_other {
                    let mut current = state.video_current.lock().unwrap_or_else(|e| e.into_inner());
                    if current.as_ref().map(|v| v.track_id.as_ref() == Some(&worker_track_id) && matches!(v.status, crate::contracts::events::VideoStatus::Loading)).unwrap_or(false) {
                        *current = Some(crate::contracts::events::VideoState {
                            track_id: Some(worker_track_id),
                            source_url: None,
                            staged_path: None,
                            status: crate::contracts::events::VideoStatus::Unavailable,
                            position_ms: 0,
                            download_progress: None,
                            revision: None,
                            fullscreen: false,
                            generation: Generation(generation),
                        });
                        drop(current);
                        state.publish_video_state();
                    }
                }
                return;
            }
            let _ = superseded_by_other;
            // OWNERSHIP GUARD: only publish our result if the slot still
            // belongs to this request — see completion_may_publish.
            if completion_may_publish(state.video_current.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), &worker_track_id, generation) {
                // Clones for the background upgrade BEFORE the move below.
                let upgrade_source = source_url.clone();
                let upgrade_path = staged_path.clone();
                if schedule_upgrade {
                    // Advertise the upgrade before publishing Ready. The
                    // successor worker can observe the Ready transition and
                    // must still yield its heavy slot to this upgrade.
                    state.video_upgrade_waiting.store(true, Ordering::Release);
                }
                *state.video_current.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::contracts::events::VideoState {
                    track_id: Some(worker_track_id.clone()),
                    source_url,
                    staged_path,
                    status: next_status,
                    position_ms: 0,
                    download_progress: None,
                    revision: Some(1),
                    fullscreen: false,
                    generation: Generation(generation),
                });
                state.publish_video_state();
                // BACKGROUND QUALITY UPGRADE (two-tier staging): the file was
                // just pulled through the viewable QUICK ladder for a fast
                // first frame. Replace it with the full ≤1080p version out of band,
                // then republish with revision 2 so the webview hot-swaps onto
                // the upgraded bytes. The shared cancel flag is swapped by the
                // NEXT stage request, so skipping tracks aborts the upgrade at
                // its checkpoints; the ownership check keeps a superseded
                // upgrade from ever touching another request's slot.
                if schedule_upgrade {
                    let upgrade_state = state.clone();
                    let upgrade_helper = helper.clone();
                    let upgrade_cancel = Arc::clone(&cancel);
                    let upgrade_track = worker_track_id.clone();
                    let upgrade_generation = generation;
                    let upgrade_waiting = Arc::clone(&state.video_upgrade_waiting);
                    let upgrade_spawned = std::thread::Builder::new().name("luno-video-upgrade".into()).spawn(move || {
                        let _upgrade_wait_guard = VideoUpgradeWaitGuard(upgrade_waiting);
                        // Let the webview open the quick file before the
                        // replacement competes for bandwidth.
                        for _ in 0..4 {
                            if upgrade_cancel.load(Ordering::Acquire) || upgrade_state.is_closing() { return; }
                            std::thread::sleep(std::time::Duration::from_millis(250));
                        }
                        let outcome = {
                            // Resolve the destination under a SHORT lock, then
                            // release the store before the heavy work below.
                            // (The upgrade itself is serialized against
                            // prefetch downloads via video_heavy_work — see the
                            // match arm.)
                            let id = upgrade_path.as_deref()
                                .and_then(|path| std::path::Path::new(path).file_name())
                                .and_then(|name| name.to_str())
                                .and_then(|name| name.strip_prefix("current-"))
                                .and_then(|rest| rest.strip_suffix(".mp4"));
                            let destination = id.and_then(|video_id| {
                                let stager_guard = upgrade_state.video_stager.lock().unwrap_or_else(|e| e.into_inner());
                                stager_guard.as_ref().and_then(|stager| stager.external_destination(crate::video::staging::Slot::Current, video_id).ok())
                            });
                            match (id, destination) {
                                (Some(video_id), Some(destination)) => {
                                    // ONE heavy background job at a time: wait
                                    // for any prefetch download to finish
                                    // before pulling + transcoding the upgrade.
                                    // Polling try_lock (never a blocking lock)
                                    // keeps this thread responsive to the
                                    // cancel flag while it waits.
                                    let heavy = loop {
                                        if upgrade_cancel.load(Ordering::Acquire) || upgrade_state.is_closing() {
                                            return;
                                        }
                                        match upgrade_state.video_heavy_work.try_lock() {
                                            Ok(guard) => break guard,
                                            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                                        }
                                    };
                                    let outcome = crate::video::runtime::upgrade_staged_video(
                                        &upgrade_helper,
                                        upgrade_state.video_ffmpeg_dir.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
                                        &destination,
                                        &upgrade_cancel,
                                    );
                                    drop(heavy);
                                    // The file is now final quality: flip the
                                    // cache-index tier so later plays adopt it
                                    // as done instead of re-running the HD
                                    // pass on every play of a quick-tier entry.
                                    if outcome.is_ok() {
                                        let stager_guard = upgrade_state.video_stager.lock().unwrap_or_else(|e| e.into_inner());
                                        if let Some(stager) = stager_guard.as_ref() {
                                            stager.set_tier_for_video_id(&video_id.to_string(), crate::video::staging::INDEX_TIER_HIGH);
                                        }
                                    }
                                    outcome
                                }
                                (Some(_), None) => Err("video storage is unavailable".into()),
                                (None, _) => Err("staged path has no video id".into()),
                            }
                        };
                        if outcome.is_err() { return; }
                        // Republish ONLY if the slot still belongs to this
                        // exact request (same track AND same generation).
                        let follow_status = match *upgrade_state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) {
                            crate::contracts::types::PlaybackStatus::Paused => crate::contracts::events::VideoStatus::Paused,
                            _ => crate::contracts::events::VideoStatus::Playing,
                        };
                        let next_generation = upgrade_state.next_generation();
                        let mut current = upgrade_state.video_current.lock().unwrap_or_else(|e| e.into_inner());
                        let owns_slot = current.as_ref().map(|v| {
                            v.track_id.as_ref() == Some(&upgrade_track)
                                && v.generation.0 == upgrade_generation
                                && matches!(v.status, crate::contracts::events::VideoStatus::Ready | crate::contracts::events::VideoStatus::Playing | crate::contracts::events::VideoStatus::Paused)
                        }).unwrap_or(false);
                        if owns_slot {
                            *current = Some(crate::contracts::events::VideoState {
                                track_id: Some(upgrade_track),
                                source_url: upgrade_source,
                                staged_path: upgrade_path,
                                status: follow_status,
                                position_ms: 0,
                                download_progress: None,
                                revision: Some(2),
                                fullscreen: false,
                                generation: next_generation,
                            });
                            drop(current);
                            upgrade_state.publish_video_state();
                        }
                    });
                    if upgrade_spawned.is_err() {
                        state.video_upgrade_waiting.store(false, Ordering::Release);
                    }
                }
                // Interactive work is settled: speculative successor work may
                // resume. It yields to the upgrade through
                // `video_upgrade_waiting`, so the order stays
                // current-quick → current-HD → successors.
                if state.video_mode_enabled() && state.video_surface_active.load(Ordering::Acquire) {
                    state.kick_video_pipeline();
                }
            }
        });
        if let Err(_spawn_error) = spawned {
            // A rejected spawn means NO worker will ever resolve the Loading
            // state published above — the UI would sit on "Loading video
            // preview..." forever. Settle it as Unavailable before surfacing
            // the busy error. The dedupe slot is released here too, since its
            // worker will never run.
            self.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&track_id);
            *self.video_current.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::contracts::events::VideoState {
                track_id: Some(track_id),
                source_url: None,
                staged_path: None,
                status: crate::contracts::events::VideoStatus::Unavailable,
                position_ms: 0,
                download_progress: None,
                revision: None,
                fullscreen: false,
                generation: Generation(generation),
            });
            self.publish_video_state();
        }
        Ok(self.video_snapshot_json())
    }

    /// Song-page video mode records user intent separately from stage-worker
    /// admission. The song page owns retrying the current item if the worker
    /// registry is busy; a transient failure must not leave the mode stuck Off.
    fn set_video_mode(&self, enabled: bool) -> Result<Value, ContractError> {
        *self.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = enabled;
        if let Some(home) = self.settings_home.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            let settings = crate::contracts::types::SettingsInput {
                music_root: self.scan_roots().first().map(|path| path.display().to_string()),
                auto_discovery: None,
                volume: None,
                sleep_timer: None,
                global_keys: None,
                favorite_songs: self.favorites.lock().unwrap_or_else(|e| e.into_inner()).paths().map(str::to_owned).collect(),
                video_mode: Some(enabled),
                youtube_cookies_browser: None,
            };
            if let Err(error) = self.save_settings(home, settings) {
                eprintln!("[luno-video] video_mode persistence failed: {:?}", error.message);
            }
        }
        if !enabled {
            // Stop the prefetch loop and the download already in flight.
            self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
            self.video_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
            *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
            return Ok(serde_json::json!({ "video_mode": false }));
        }
        // Starting video work on a settings load while the user is browsing
        // makes every song change compete with yt-dlp/ffmpeg. The song page's
        // `SetVideoSurface(true)` is the kick point; enabling the mode while
        // that page is already open still stages immediately.
        if self.video_surface_active.load(Ordering::Acquire) {
            self.kick_video_pipeline();
        }
        Ok(serde_json::json!({ "video_mode": true }))
    }

    fn audible_video_track(&self) -> Option<TrackId> {
        // Resolve the selected owner before the last audible identity. During
        // an asynchronous queue load, current_track intentionally stays on the
        // old output until the replacement starts; staging that old ID races
        // the song page's request for the selected track.
        let (discover_active, discover_item) = self.discover.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|mode| mode.is_active())
            .map(|mode| (
                true,
                mode.current_recommendation().or_else(|| mode.pending_focus()).cloned(),
            ))
            .unwrap_or((false, None));
        let queued = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
        let focused_preview = self.preview_session.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|session| session.is_active() && !session.is_prefetch())
            .and_then(|session| session.current().cloned());
        let last_audible = self.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone();
        selected_video_target(discover_active, discover_item, focused_preview, queued, last_audible)
    }

    pub fn video_mode_enabled(&self) -> bool {
        *self.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `track`'s video slot is alive: resolved, or Loading WITH a
    /// live worker behind it. A Loading slot WITHOUT an inflight marker is a
    /// corpse — its worker was cancelled by a supersede (e.g. the old
    /// double-kick-per-switch race) and nothing would ever resolve it, which
    /// read as "the paused song's video never loads". Such slots must be
    /// restaged, not skipped.
    fn current_video_live(&self, track: &TrackId) -> bool {
        let current = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
        let Some(video) = current.as_ref() else { return false; };
        if video.track_id.as_ref() != Some(track) { return false; }
        match video.status {
            crate::contracts::events::VideoStatus::Ready
            | crate::contracts::events::VideoStatus::Playing
            | crate::contracts::events::VideoStatus::Paused => true,
            crate::contracts::events::VideoStatus::Loading => {
                self.video_staging_inflight.lock().unwrap_or_else(|e| e.into_inner()).contains(track)
            }
            _ => false,
        }
    }

    /// True while `track`'s video slot is Loading. Used to yield speculative
    /// prefetch to the current track's own worker (current-first priority).
    fn video_current_loading(&self, track: &TrackId) -> bool {
        self.video_current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|video| {
                video.track_id.as_ref() == Some(track)
                    && matches!(video.status, crate::contracts::events::VideoStatus::Loading)
            })
    }

    /// Video-mode core: stage the audible track, then sequentially prepare
    /// quick-tier video for the next [`VIDEO_PREFETCH_DEPTH`] tracks from the
    /// authoritative context. Focused preview uses physical successors;
    /// Discover uses its projected recommendation queue. An explicit initial
    /// recommendation preparation pass also runs while song-page video mode
    /// is disabled: its temporary five-item assets are part of preparation,
    /// rather than ordinary physical-queue video mode.
    /// Debounced auto-staging for a new track. Each new start supersedes the
    /// pending kick (`video-kick` is a latest-wins task key), so a burst only
    /// stages the selection the user settles on.
    fn schedule_video_pipeline_kick(&self) {
        // The song page is the only place video work is useful. Enforce the
        // invariant here too, not just at the caller: a kick scheduled while
        // the page was open must not fire after the user has gone back to the
        // library, where it competes with playback and transport.
        if !self.video_mode_enabled() || !self.video_surface_active.load(Ordering::Acquire) {
            return;
        }
        // Stop any pass already running for the previous selection right away
        // (not 700 ms later): a skip burst must not keep a previous track's
        // yt-dlp downloads alive while the user is flying past.
        self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
        *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
        let state = self.clone();
        let _ = self.submit(self.generation("video-kick", self.next_generation()), move |token| {
            let deadline = std::time::Instant::now() + VIDEO_AUTO_STAGE_SETTLE;
            while std::time::Instant::now() < deadline {
                if token.is_cancelled() || state.is_closing() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if token.is_cancelled()
                || state.is_closing()
                || !state.video_mode_enabled()
                || !state.video_surface_active.load(Ordering::Acquire)
            {
                return;
            }
            state.kick_video_pipeline();
        });
    }

    pub fn kick_video_pipeline(&self) {
        let video_mode_enabled = self.video_mode_enabled();
        let preview_recommendations = {
            let session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            session
                .as_ref()
                .filter(|session| session.is_active() && session.is_prefetch())
                .map(|session| session.window().to_vec())
        };
        if !video_mode_enabled && preview_recommendations.is_none() { return; }
        let preview_pending = preview_recommendations.as_ref().is_some_and(|recommendations| {
            let session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            session.as_ref().is_some_and(|session| {
                recommendations.iter().any(|key| {
                    !session.is_prepared(key) && !session.unavailable().contains(key)
                })
            })
        });
        if preview_pending {
            // A fresh recommendation window supersedes any older successor
            // pass, while the new pass below starts the audible item and the
            // temporary recommendation videos together.
            self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
        }
        let helper = match self.video_helper.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(helper) => helper,
            None => return,
        };
        // SUPERSEDE FIRST: a track switch must never be gated on a previous
        // pass that can sit inside a yt-dlp download for minutes. Cancel +
        // install a fresh flag BEFORE any running-gate logic; an old worker
        // exits at its next checkpoint (every loop iteration checks these).
        self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&cancel);
        *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = true;

        let (current, queue) = {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            (playback.current_index(), playback.queue().to_vec())
        };
        let audible = self.audible_video_track()
            .or_else(|| current.and_then(|index| queue.get(index).cloned()));
        let focused_preview = self
            .preview_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|session| session.is_active() && !session.is_prefetch())
            && !self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|mode| mode.is_active());
        // Track the CURRENT id so speculative prefetch can yield the staging
        // lock to it (below): otherwise a prefetch download can win the lock
        // and the current video spins with no progress until the prefetch ends.
        let current_id = audible.clone();
        let plan = preview_recommendations
            .as_deref()
            // Recommendation preparation owns its five temporary videos even
            // with song-page video mode off. The audible library track remains
            // governed by that setting and must not be downloaded as a side
            // effect of preparing recommendations.
            .map(|recommendations| recommendation_video_plan(if video_mode_enabled { audible.clone() } else { None }, recommendations))
            .unwrap_or_else(|| audible_video_plan(&queue, current, audible, focused_preview, VIDEO_PREFETCH_DEPTH));
        // Resolve the (at most six) planned ids in ONE library pass. This
        // used to clone the whole library snapshot on every track start.
        let mut missing = Vec::new();
        let mut plans: Vec<(TrackId, String, Option<String>)> = {
            let library = self.library.lock().unwrap_or_else(|e| e.into_inner());
            plan.into_iter()
                .filter_map(|id| match library.tracks.iter().find(|track| track.id == id) {
                    Some(track) => Some((id, track.title.clone(), track.artist.clone())),
                    None => {
                        missing.push(id);
                        None
                    }
                })
                .collect()
        };
        for id in missing {
            if let Some(seed) = self.seed_for(&id.0) {
                plans.push((id, seed.title, Some(seed.artist)));
            }
        }

        if self.tasks.active_count() >= VIDEO_STAGE_PRESSURE_LIMIT {
            // Leave headroom for transport and the settled track's own
            // staging; a prefetch pass must never crowd out playback loads.
            *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
            return;
        }
        let state = self.clone();
        let cancel_error_path = Arc::clone(&cancel);
        let spawned = self.submit(self.generation("video-prefetch", self.next_generation()), move |_token| {
            for (track_id, title, artist) in plans {
                if cancel.load(Ordering::Acquire) || state.is_closing() { break; }
                if state.video_mode_changed_since(&cancel) { break; }
                // Skip only when the slot is ALIVE (resolved, or Loading with
                // a live worker). A Loading corpse — superseded worker, no
                // inflight marker — must fall through and restage, or the
                // track sits on "Loading video preview..." until some other
                // trigger happens to run (the paused-song video complaint).
                if state.current_video_live(&track_id) {
                    continue;
                }
                // CURRENT slot work must go through the same machinery as a
                // manual request so the UI sees Loading → Ready events.
                let is_current = current_id.as_ref() == Some(&track_id);
                if is_current {
                    // Coordinated: this pass owns the current item, so staging
                    // it must not cancel the pass itself.
                    let _ = state.video_stage_track_inner(track_id.clone(), false);
                } else {
                    // Current-first priority: do not steal the staging lock
                    // while the CURRENT track's video is still Loading. Its
                    // worker is the one publishing the live percentage; a
                    // speculative prefetch winning the lock left the spinner
                    // with no number until the prefetch finished.
                    if let Some(current_id) = &current_id {
                        while state.video_current_loading(current_id) {
                            if cancel.load(Ordering::Acquire)
                                || state.is_closing()
                                || state.video_mode_changed_since(&cancel)
                            {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                    }
                    // Next-slot prefetch must NOT block on video_stager: a
                    // staging worker holds that lock for its whole download,
                    // and blocking here parked the pass (deaf to cancellation)
                    // for minutes. Poll the lock with cancellation checkpoints.
                    let stager_snapshot = loop {
                        if cancel.load(Ordering::Acquire)
                            || state.is_closing()
                            || state.video_mode_changed_since(&cancel)
                        {
                            break None;
                        }
                        match state.video_stager.try_lock() {
                            Ok(guard) => break Some(guard.clone()),
                            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    };
                    if let Some(Some(stager)) = stager_snapshot {
                        // ONE heavy background job at a time: wait here while a
                        // quality-upgrade transcode runs (and vice versa).
                        // Polling try_lock keeps this worker responsive to
                        // cancellation — a blocking `.lock()` would park it
                        // deaf to track switches for the whole wait.
                        let heavy = loop {
                            if cancel.load(Ordering::Acquire)
                                || state.is_closing()
                                || state.video_mode_changed_since(&cancel)
                            {
                                break None;
                            }
                            // The current track's high-tier replacement has
                            // already published its quick file and is waiting
                            // for this same heavy-work mutex. Keep successors
                            // out until that upgrade either completes or is
                            // cancelled by a track switch.
                            if state.video_upgrade_waiting.load(Ordering::Acquire) {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                                continue;
                            }
                            match state.video_heavy_work.try_lock() {
                                Ok(guard) => break Some(guard),
                                Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                            }
                        };
                        if let Some(_heavy_guard) = heavy {
                            crate::video::runtime::prefetch_track(
                                &helper,
                                state.video_ffmpeg_dir.lock().unwrap_or_else(|e| e.into_inner()).as_deref(),
                                &stager,
                                artist.as_deref(),
                                &title,
                                &cancel,
                            );
                        }
                    }
                }
            }
            // Reset the gate ONLY when this pass is still the installed one —
            // a superseded worker must never clear a newer pass's flag.
            if !state.video_mode_changed_since(&cancel) {
                *state.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
            }
        });
        if spawned.is_err() {
            if !self.video_mode_changed_since(&cancel_error_path) {
                *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
            }
        }
    }

    fn video_mode_changed_since(&self, cancel: &Arc<AtomicBool>) -> bool {
        // The orchestrator swaps in a fresh flag whenever it re-runs; holding
        // a stale flag means this pass was superseded.
        !Arc::ptr_eq(&self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()), cancel)
    }

    fn video_mutate(&self, mutate: impl FnOnce(&mut crate::contracts::events::VideoState)) -> Result<Value, ContractError> {        let mut guard = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            Some(video) if video.staged_path.is_some() || matches!(video.status, crate::contracts::events::VideoStatus::Paused | crate::contracts::events::VideoStatus::Playing) => {
                mutate(video);
                Ok(crate::video::runtime::video_state_json(video))
            }
            _ => Err(ContractError { code: ErrorCode::NotFound, message: "no active video".into(), retryable: false }),
        }
    }

    /// Resolves the binaries the preview worker shells out to.  The helper
    /// follows the downloader's process contract; ffmpeg is the bundled
    /// LGPL build or a PATH fallback.
    pub fn set_preview_toolchain(&self, helper: Option<PathBuf>, ffmpeg: Option<PathBuf>) {
        *self.preview_helper.lock().unwrap_or_else(|e| e.into_inner()) = helper;
        *self.preview_ffmpeg.lock().unwrap_or_else(|e| e.into_inner()) = ffmpeg;
    }

    /// Removes every published preview asset.  The preview directory is
    /// disposable by design: nothing outside it references these files.
    pub fn cleanup_previews(&self) {
        let _ = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).cleanup_session(None);
    }

    /// Library tracks expressed as discovery recommendations for
    /// local-result filtering (per AC-DISC-02: filter local and duplicate
    /// results before delivery).
    fn library_recommendations(&self) -> Vec<Recommendation> {
        self.library()
            .tracks
            .into_iter()
            .filter_map(|track| {
                let title = track.title.trim().to_owned();
                let artist = track.artist.unwrap_or_default().trim().to_owned();
                if title.is_empty() {
                    return None;
                }
                Some(Recommendation {
                    artist,
                    title,
                    match_score: 0.0,
                    artwork_url: None,
                })
            })
            .collect()
    }

    fn preview_ids(seeds: &[PreviewSeed]) -> Result<Vec<TrackId>, ContractError> {
        let ids = seeds
            .iter()
            .map(|seed| {
                let key = crate::preview::assets::safe_key(&format!("{}-{}", seed.artist.trim(), seed.title.trim()))
                    .map_err(|error| ContractError::invalid(format!("{error:?}")))?;
                TrackId::new(key)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = std::collections::HashSet::new();
        Ok(ids.into_iter().filter(|id| seen.insert(id.0.clone())).collect())
    }

    /// Begins (or restarts) a preview session around the tapped
    /// recommendation, captures the physical playback queue, raises the
    /// prefetch window, and reports the session projection.
    fn preview_tap(&self, seeds: &[PreviewSeed], key: &str) -> Result<Value, ContractError> {
        if seeds.is_empty() || seeds.len() > MAX_PREVIEW_SEEDS {
            return Err(ContractError::invalid("preview seeds must contain between 1 and 50 items"));
        }
        let ids = Self::preview_ids(seeds)?;
        let tapped = TrackId::new(key)?;
        if !ids.iter().any(|id| id == &tapped) {
            return Err(ContractError::invalid("tapped preview key is not among the seeds"));
        }
        // A tap is an explicit handoff from the rolling discover queue to a
        // focused preview session. Restore the physical queue first so the
        // preview session never captures temporary recommendation IDs as its
        // supposed library queue.
        let discover_active = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|mode| mode.is_active());
        if discover_active {
            self.handoff_discover_to_preview();
        }
        let (queue, index) = {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            let queue = playback.queue().to_vec();
            if queue.is_empty() {
                return Err(ContractError {
                    code: ErrorCode::Unavailable,
                    message: "a preview session requires an active playback queue".into(),
                    retryable: false,
                });
            }
            (queue, playback.current_index().unwrap_or(0))
        };
        self.cancel_preview_tasks();
        let generation: u64 = self.next_generation().0;
        let session = PreviewSession::start(generation, queue, index, ids, &tapped)
            .ok_or_else(|| ContractError::invalid("preview session could not start"))?;
        *self.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
        self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
        *self.preview_seeds.lock().unwrap_or_else(|e| e.into_inner()) = seeds.to_vec();
        self.preview_cancelled.store(false, Ordering::Release);
        self.spawn_preview_driver(generation)?;
        // Adopt cached files before publishing the entry snapshot. A ready
        // row must never flash back to "Finding a playable source" merely
        // because the user left and re-entered focused playback.
        self.adopt_existing_preview_window(generation);
        self.ensure_window_prepared(generation);
        self.preview_snapshot_value()
    }

    /// Stages the first recommendation window without entering discover mode,
    /// changing the playback queue, or starting audio.
    fn preview_prefetch(&self, seeds: &[PreviewSeed]) -> Result<Value, ContractError> {
        if seeds.is_empty() || seeds.len() > MAX_PREVIEW_SEEDS {
            return Err(ContractError::invalid("preview seeds must contain between 1 and 50 items"));
        }
        let ids = Self::preview_ids(seeds)?;
        let (queue, index) = {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            if playback.current().is_none() {
                return Err(ContractError { code: ErrorCode::Unavailable, message: "preview prefetch needs a playing track".into(), retryable: true });
            }
            (playback.queue().to_vec(), playback.current_index().unwrap_or(0))
        };
        let (had_session, active_session, active_prefetch, same_recommendations) = self
            .preview_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|session| (
                true,
                session.is_active(),
                session.is_active() && session.is_prefetch(),
                session.recommendations() == ids.as_slice(),
            ))
            .unwrap_or((false, false, false, false));
        if active_session && !active_prefetch {
            return self.preview_snapshot_value();
        }
        // React can re-issue prefetch when the route changes while the audible
        // seed stays the same. The existing session already owns those assets;
        // restarting it used to delete the completed files and begin again.
        if active_prefetch && same_recommendations {
            return self.preview_snapshot_value();
        }
        self.cancel_preview_tasks();
        if had_session && !same_recommendations {
            // A genuinely different seed replaces the bounded temporary
            // cache. Mode changes for the same seed keep completed files.
            let _ = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).cleanup_session(None);
        }
        let generation = self.next_generation().0;
        let session = PreviewSession::start_prefetch(generation, queue, index, ids)
            .ok_or_else(|| ContractError::invalid("preview prefetch could not start"))?;
        *self.preview_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
        self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
        *self.preview_seeds.lock().unwrap_or_else(|e| e.into_inner()) = seeds.to_vec();
        self.preview_cancelled.store(false, Ordering::Release);
        self.spawn_preview_driver(generation)?;
        self.adopt_existing_preview_window(generation);
        self.ensure_window_prepared(generation);
        // Audio preparation is serialized by the preview driver. The video
        // pass is speculative and used to start here regardless of video mode
        // or visibility — five recommendation videos downloaded on every song
        // while the user browsed All Music, which is what made occasional
        // transport clicks wait behind yt-dlp/ffmpeg. Video assets now stage
        // only on the visible song page (the same rule as ordinary playback);
        // preview audio preparation is unchanged.
        if self.video_mode_enabled() && self.video_surface_active.load(Ordering::Acquire) {
            self.kick_video_pipeline();
        }
        self.preview_snapshot_value()
    }

    fn preview_step(&self, forward: bool) -> Result<Value, ContractError> {
        let generation = {
            let session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            let Some(session) = session.as_ref() else {
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "no active preview session".into(),
                    retryable: false,
                });
            };
            if !session.is_active() || session.is_prefetch() {
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "no focused preview session".into(),
                    retryable: false,
                });
            }
            session.generation()
        };
        let action = {
            let mut session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            let session = session.as_mut().expect("guarded above");
            if forward { session.next() } else { session.previous() }
        };
        match action {
            action @ SessionAction::Play(_) => {
                self.handle_session_action(action, generation);
                self.publish_preview_snapshot(generation);
                self.preview_snapshot_value()
            }
            SessionAction::Wait(_) => {
                self.ensure_current_prepared(generation);
                self.publish_preview_snapshot(generation);
                self.preview_snapshot_value()
            }
            action @ (SessionAction::LeaveToNext { .. } | SessionAction::ReturnToSeed { .. } | SessionAction::Ended) => {
                self.handle_session_action(action, generation);
                self.publish_preview_snapshot(generation);
                self.preview_snapshot_value()
            }
        }
    }

    fn preview_cancel(&self) -> Result<Value, ContractError> {
        let (generation, handoff, focused) = {
            let mut session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            let Some(session) = session.as_mut() else {
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "no active preview session".into(),
                    retryable: false,
                });
            };
            let focused = !session.is_prefetch();
            let handoff = session.invalidate(self.next_generation().0);
            (session.generation(), handoff, focused)
        };
        self.preview_cancelled.store(true, Ordering::Release);
        self.tasks.cancel_key("preview-heartbeat");
        self.cancel_preview_tasks();
        if focused { self.restore_preview_queue(handoff.queue, handoff.index); }
        self.publish_preview_snapshot(generation);
        self.preview_snapshot_value()
    }

    /// The session driver applies worker completions while the session is
    /// still current and publishes a snapshot after every transition.
    fn spawn_preview_driver(&self, generation: u64) -> Result<(), ContractError> {
        let (tx, rx) = std::sync::mpsc::channel::<PreviewCompletion>();
        *self.preview_completions.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let state = self.clone();
        let session = self.preview_session.clone();
        let key = format!("preview-driver-{generation}");
        self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner()).push(key.clone());
        let spec = self.generation(key, Generation(generation));
        let submitted = self.submit(spec, move |task_token| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut disconnected = false;
                while !state.is_closing() && !task_token.is_cancelled() {
                    let current = session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.is_active() && s.generation() == generation);
                    if !current { break; }
                    match rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(PreviewCompletion::Prepared { key, path }) => {
                            state.finish_preview_task(generation, &key);
                            let discover_path = path.clone();
                            let action = session.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|s| s.prepared_asset(generation, TrackId(key.clone()), path)).unwrap_or(SessionAction::Ended);
                            state.publish_preview_snapshot(generation);
                            state.handle_session_action(action, generation);
                            state.ensure_window_prepared(generation);
                            state.adopt_preview_asset_for_discover(&key, discover_path);
                            // The initial prefetch pass already owns the whole
                            // recommendation window. Re-kicking it after every
                            // serialized audio completion would cancel whichever
                            // successor video is downloading and restart it from
                            // the first item. Focused sessions still re-kick so a
                            // tapped item can stage its audible overlay.
                            let prefetch_active = session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.is_active() && s.is_prefetch());
                            if !prefetch_active { state.kick_video_pipeline(); }
                        }
                        Ok(PreviewCompletion::Progress { key, percent }) => {
                            if let Some(session) = session.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                                session.set_progress(generation, TrackId(key), percent);
                            }
                            state.publish_preview_snapshot(generation);
                        }
                        Ok(PreviewCompletion::Failed { key, error }) => {
                            state.finish_preview_task(generation, &key);
                            eprintln!("[luno-preview] preparation failed for {key}: {error}");
                            let id = TrackId::new(key.clone()).unwrap_or_else(|_| TrackId(key.clone()));
                            let action = session.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|s| s.failed_asset(generation, &id)).unwrap_or(SessionAction::Ended);
                            // Per-row truth: the preview snapshot's `unavailable`
                            // list drives "Preview unavailable" on the exact row.
                            // A global error event added nothing and, because the
                            // rolling prefetch retries every seed, it stacked an
                            // undismissable banner on every failed recommendation
                            // ("preview could not be prepared").
                            state.publish_preview_snapshot(generation);
                            state.handle_session_action(action, generation);
                            state.ensure_window_prepared(generation);
                            state.mark_preview_asset_failed_in_discover(&key);
                            let prefetch_active = session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.is_active() && s.is_prefetch());
                            if !prefetch_active { state.kick_video_pipeline(); }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            // Task admission is bounded. If an item could not
                            // start while the registry was full, retry after
                            // other work has had time to release its slot.
                            state.ensure_window_prepared(generation);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                disconnected
            }));
            if !state.is_closing() && !matches!(outcome, Ok(false)) {
                state.stop_preview_driver(generation, true);
            }
        });
        if let Err(error) = submitted {
            self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|task| task != &format!("preview-driver-{generation}"));
            *self.preview_completions.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.stop_preview_driver(generation, false);
            return Err(match error {
                SpawnError::AtCapacity => ContractError { code: ErrorCode::Busy, message: "preview preparation is waiting for background task capacity".into(), retryable: true },
                SpawnError::ShuttingDown => ContractError { code: ErrorCode::ShuttingDown, message: "backend is shutting down".into(), retryable: false },
                SpawnError::ThreadSpawnFailed => ContractError { code: ErrorCode::Internal, message: "preview completion driver could not start".into(), retryable: true },
            });
        }
        Ok(())
    }

    fn stop_preview_driver(&self, generation: u64, mark_pending_unavailable: bool) {
        let stopped = {
            let mut session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            session.as_mut().and_then(|session| {
                if !session.is_active() || session.generation() != generation { return None; }
                let prefetch = session.is_prefetch();
                if mark_pending_unavailable { session.fail_pending(generation); }
                let handoff = session.invalidate(self.next_generation().0);
                Some((session.generation(), !prefetch, handoff))
            })
        };
        let Some((snapshot_generation, restore_audio, handoff)) = stopped else { return };
        self.preview_cancelled.store(true, Ordering::Release);
        *self.preview_completions.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.cancel_preview_tasks();
        if restore_audio { self.restore_preview_queue(handoff.queue, handoff.index); }
        self.publish_preview_snapshot(snapshot_generation);
    }

    fn finish_preview_task(&self, generation: u64, key: &str) {
        let task_key = format!("preview-{generation}-{key}");
        self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|task| task != &task_key);
    }

    fn handle_session_action(&self, action: SessionAction, generation: u64) {
        let owns_generation = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .is_some_and(|session| session.generation() == generation);
        if !owns_generation { return; }
        match action {
            SessionAction::Play(key) => {
                let is_current = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    .is_some_and(|session| session.is_active() && session.current() == Some(&key));
                if !is_current { return; }
                // A preserved focused session can finish after Discover has
                // selected another row. Its file remains reusable, but it
                // must not take audio ownership back from that selection.
                let selected = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
                let discover_allows_play = self.discover.lock().unwrap_or_else(|e| e.into_inner())
                    .as_ref().filter(|mode| mode.is_active()).map(|mode| {
                        let (projected, index) = mode.projected();
                        selected.as_ref() == Some(&key)
                            || (mode.pending_focus() == Some(&key) && selected.as_ref() == projected.get(index))
                    }).unwrap_or(true);
                if !discover_allows_play {
                    return;
                }
                if let Ok(path) = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).ready_path(&key.0) {
                    self.play_preview_audio(key, path, generation);
                }
            }
            SessionAction::Wait(key) => {
                let (prepared, unavailable) = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    .map(|session| (session.is_prepared(&key), session.unavailable().contains(&key)))
                    .unwrap_or((false, false));
                if !prepared && !unavailable { self.ensure_prepared(generation, &key); }
            }
            SessionAction::LeaveToNext { queue, index } => {
                self.tasks.cancel_key("preview-heartbeat");
                self.cancel_preview_tasks();
                self.restore_preview_queue(queue, index);
            }
            SessionAction::ReturnToSeed { queue, index } => {
                self.tasks.cancel_key("preview-heartbeat");
                self.cancel_preview_tasks();
                self.restore_preview_queue(queue, Some(index));
            }
            SessionAction::Ended => {
                self.tasks.cancel_key("preview-heartbeat");
                self.cancel_preview_tasks();
            }
        }
    }

    fn restore_preview_queue(&self, queue: Vec<TrackId>, index: Option<usize>) {
        #[cfg(target_os = "macos")]
        let mut owner = self.playback_owner_lock();
        #[cfg(target_os = "macos")]
        let playback_owner = Self::advance_playback_owner(&mut owner);
        #[cfg(target_os = "macos")]
        self.tasks.cancel_key("playback-heartbeat");
        if let Some(index) = index {
            self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(queue, index);
        } else {
            self.playback.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        self.publish_queue_snapshot();
        #[cfg(target_os = "macos")]
        if index.is_some() { let _ = self.start_current_track_with_owner(playback_owner); }
    }

    /// A preview asset that could not be loaded/played must stop the transport
    /// from reporting the (silent) recommendation as playing.
    #[cfg(target_os = "macos")]
    fn publish_preview_failure_status(&self) {
        if let Ok(mut backend) = self.audio.lock() {
            let _ = backend.stop();
        }
        if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            clock.stop();
        }
        *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::contracts::types::PlaybackStatus::Stopped;
        *self.current_track.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let snapshot = self.playback_snapshot(
            crate::contracts::types::PlaybackStatus::Stopped,
            Duration::ZERO,
            None,
        );
        self.publish_playback(snapshot, None);
    }

    #[cfg(target_os = "macos")]
    fn play_preview_audio(&self, key: TrackId, path: PathBuf, generation: u64) {
        let mut owner = self.playback_owner_lock();
        let still_selected = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .is_some_and(|session| session.is_active() && session.generation() == generation && session.current() == Some(&key));
        if !still_selected { return; }
        let playback_owner = Self::advance_playback_owner(&mut owner);
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        self.tasks.cancel_key("preview-heartbeat");
        // The backend handoff can wait for a cold producer. Keep it on the
        // playback worker so a ready-row tap returns before that wait.
        let state = self.clone();
        let task_key = format!("preview-audio-{generation}");
        self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner()).push(task_key.clone());
        let rejected_key = key.clone();
        let admitted = self.submit(self.generation(task_key, Generation(generation)), move |token| {
            if token.is_cancelled() { return; }
            let selected_owner = {
                let owner = state.playback_owner_lock();
                *owner == playback_owner && state.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    .is_some_and(|session| session.is_active() && session.generation() == generation && session.current() == Some(&key))
            };
            if !selected_owner { return; }
            let loaded = {
                let mut backend = match state.audio.lock() { Ok(backend) => backend, Err(_) => return };
                match backend.load_streaming(&path) {
                    Ok(info) => info,
                    Err(error) => {
                        eprintln!("[luno-preview] audio load failed for {}: {error:?}", key.0);
                        drop(backend);
                        let owner = state.playback_owner_lock();
                        let still_selected = state.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                            .is_some_and(|session| session.is_active() && session.generation() == generation && session.current() == Some(&key));
                        if token.is_cancelled() || *owner != playback_owner || !still_selected { return; }
                        // Truthful failure: mark the asset unavailable so the row
                        // reads "Preview unavailable" instead of sticking on
                        // "Previewing now" with a frozen footer tracker.
                        let action = state.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|s| s.failed_asset(generation, &key)).unwrap_or(SessionAction::Ended);
                        // Per-row failure only; the global error stream is for
                        // commands, not a retrying autoplay pipeline. The
                        // transport must also stop claiming it is playing: the
                        // stream was stopped before the load attempt.
                        state.publish_preview_snapshot(generation);
                        state.publish_preview_failure_status();
                        drop(owner);
                        state.handle_session_action(action, generation);
                        return;
                    }
                }
            };
            if token.is_cancelled() { return; }
            let owner = state.playback_owner_lock();
            let still_selected = state.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                .is_some_and(|session| session.is_active() && session.generation() == generation && session.current() == Some(&key));
            if token.is_cancelled() || *owner != playback_owner || !still_selected { return; }
            {
                let mut backend = match state.audio.lock() { Ok(backend) => backend, Err(_) => return };
                if token.is_cancelled() { return; }
                if let Err(error) = backend.play() {
                    eprintln!("[luno-preview] audio play failed for {}: {error:?}", key.0);
                    drop(backend);
                    let action = state.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|s| s.failed_asset(generation, &key)).unwrap_or(SessionAction::Ended);
                    state.publish_preview_snapshot(generation);
                    state.publish_preview_failure_status();
                    drop(owner);
                    state.handle_session_action(action, generation);
                    return;
                }
            }
            if token.is_cancelled() { return; }
            *state.clock.lock().unwrap_or_else(|e| e.into_inner()) = Some(PlaybackClock::new(loaded.duration));
            if let Some(clock) = state.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.start(0.0); }
            *state.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.clone());
            *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
            state.record_recent(key.clone());
            state.discover_track_started(&key);
            // Publish immediately so the footer leaves its stale library
            // position instead of sticking, then heartbeat the preview
            // position the same way library playback does.
            let snapshot = state.playback_snapshot(
                crate::contracts::types::PlaybackStatus::Playing,
                Duration::ZERO,
                loaded.duration,
            );
            state.publish_playback(snapshot, Some(key.clone()));
            drop(owner);
            let heartbeat_key = key.clone();
            // Keep the clock on the admitted audio worker. A second registry
            // admission could fail under preview/video load and silently
            // leave the footer position frozen after playback had started.
            while !token.is_cancelled() && !state.is_closing() {
                    std::thread::sleep(crate::playback::clock::HEARTBEAT);
                    if token.is_cancelled() || state.is_closing() { break; }
                    // Stop when the session moved on: another preview (or a
                    // library resume) owns the output now.
                    let still_current = state.current_track.lock().unwrap_or_else(|e| e.into_inner()).as_ref() == Some(&heartbeat_key);
                    if !still_current { break; }
                    let (position, duration) = {
                        let backend = match state.audio.lock() { Ok(backend) => backend, Err(_) => break };
                        let position = match backend.position() { Ok(position) => position, Err(_) => break };
                        let duration = backend.duration().ok().flatten();
                        (position, duration)
                    };
                    let mut owner = state.playback_owner_lock();
                    if *owner != playback_owner || token.is_cancelled() { break; }
                    let preview_still_current = state.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                        .is_some_and(|session| session.is_active() && session.generation() == generation && session.current() == Some(&heartbeat_key));
                    if !preview_still_current { break; }
                    let status = *state.playback_status.lock().unwrap_or_else(|e| e.into_inner());
                    let due = state.clock.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|clock| clock.completion_due(position, true, position));
                    if due && state.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut().is_some_and(|clock| clock.dispatch_completion()) {
                        // Focused preview is one audible overlay. Natural
                        // completion follows the same physical Next policy as
                        // the global transport; only Discover mode autoplays
                        // recommendation successors.
                        let next_owner = AppState::advance_playback_owner(&mut owner);
                        state.tasks.cancel_key("preview-heartbeat");
                        let _ = state.next_track_with_owner(next_owner);
                        break;
                    }
                    let snapshot = state.playback_snapshot(status, position, duration);
                    state.publish_playback(snapshot, None);
                    drop(owner);
                }
        });
        drop(owner);
        if let Err(error) = admitted {
            eprintln!("[luno-preview] audio worker unavailable for {}: {error:?}", rejected_key.0);
            let owner = self.playback_owner_lock();
            let still_selected = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                .is_some_and(|session| session.is_active() && session.generation() == generation && session.current() == Some(&rejected_key));
            if *owner != playback_owner || !still_selected { return; }
            let _ = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                .map(|session| session.failed_asset(generation, &rejected_key));
            self.publish_preview_snapshot(generation);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn play_preview_audio(&self, _key: TrackId, _path: PathBuf, _generation: u64) {}

    fn ensure_window_prepared(&self, generation: u64) {
        let keys = {
            let session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            session.as_ref().filter(|s| s.is_active() && s.generation() == generation).map(|s| s.window().to_vec()).unwrap_or_default()
        };
        let raised = self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for key in keys {
            let (prepared, unavailable) = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                .map(|s| (s.is_prepared(&key), s.unavailable().contains(&key)))
                .unwrap_or((false, false));
            let task_key = format!("preview-{generation}-{}", key.0);
            if !prepared && !unavailable && !raised.iter().any(|task| task == &task_key) {
                // One yt-dlp helper at a time. Launching the whole six-item
                // window concurrently exhausted the bundled executable and
                // made the tapped item lose the race to its own prefetches.
                // Failed rows stay terminal until explicit selection retries
                // them; otherwise the first unavailable key starves its five
                // successors in this ordered window.
                self.ensure_prepared(generation, &key);
                break;
            }
        }
    }

    fn adopt_existing_preview_window(&self, generation: u64) {
        let keys = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|session| session.window().to_vec()).unwrap_or_default();
        for key in keys {
            let path = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).ready_path(&key.0).ok().filter(|path| path.is_file());
            let Some(path) = path else { continue };
            let action = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|session| session.prepared_asset(generation, key, path)).unwrap_or(SessionAction::Ended);
            self.handle_session_action(action, generation);
        }
        self.publish_preview_snapshot(generation);
    }

    fn ensure_current_prepared(&self, generation: u64) {
        let current = { self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.current().cloned()) };
        if let Some(key) = current {
            let prepared = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.is_prepared(&key));
            if !prepared { self.ensure_prepared(generation, &key); }
        }
    }

    fn ensure_prepared(&self, generation: u64, key: &TrackId) {
        // A worker may have published the file just as a focused tap or a
        // next/previous action invalidated its old session. Re-adopt that
        // atomically published asset before raising another helper. Without
        // this check a ready recommendation was downloaded a second time.
        let existing = self
            .preview_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ready_path(&key.0)
            .ok()
            .filter(|path| path.is_file());
        if let Some(path) = existing {
            let action = self
                .preview_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .map(|session| session.prepared_asset(generation, key.clone(), path))
                .unwrap_or(SessionAction::Ended);
            self.handle_session_action(action, generation);
            self.publish_preview_snapshot(generation);
            return;
        }
        let Some(query) = self.seed_for(&key.0) else { return };
        let query = format!("{} {}", query.artist.trim(), query.title.trim());
        let task_key = format!("preview-{generation}-{}", key.0);
        {
            let mut raised = self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner());
            if raised.iter().any(|task| task == &task_key) { return; }
            raised.push(task_key.clone());
        }
        let state = self.clone();
        let store = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // The store and session generations are independent counters; the
        // store's own download() gates publishes against its generation, so
        // tasks capture the store generation at raise time.
        let store_generation = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).current_generation();
        let helper = self.preview_helper.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ffmpeg = self.preview_ffmpeg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let key_for_task = key.clone();
        let generation_capture = generation;
        let sender = self.preview_completions.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let spec = self.generation(task_key.clone(), Generation(generation));
        let task_key_for_worker = task_key.clone();
        let submitted = self.submit(spec, move |task_token| {
            let progress_sender = sender.clone();
            let progress_key = key_for_task.0.clone();
            let progress = std::sync::Arc::new(move |percent| { if let Some(sender) = &progress_sender { let _ = sender.send(PreviewCompletion::Progress { key: progress_key.clone(), percent }); } });
            let completion = prepare_one_safely(&key_for_task, || {
                prepare_one(&store, store_generation, &key_for_task, &query, &helper, &ffmpeg, &task_token, progress)
            });
            if let Some(sender) = sender {
                let current = state
                    .tasks
                    .is_current(&TaskSpec::new(&task_key_for_worker, Generation(generation_capture), None));
                if current { let _ = sender.send(completion); }
            }
        });
        if let Err(error) = submitted {
            self.finish_preview_task(generation, &key.0);
            match error {
                // Capacity pressure is transient, unlike a media-source
                // failure. Leave the row pending; the driver retries it.
                SpawnError::AtCapacity => {}
                SpawnError::ShuttingDown => {}
                SpawnError::ThreadSpawnFailed => {
                    if let Some(sender) = self.preview_completions.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                        let _ = sender.send(PreviewCompletion::Failed { key: key.0.clone(), error: "preview task could not start".into() });
                    }
                }
            }
        }
    }
}

fn prepare_one_safely(key: &TrackId, work: impl FnOnce() -> PreviewCompletion) -> PreviewCompletion {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| PreviewCompletion::Failed {
        key: key.0.clone(),
        error: "recommendation preparation worker panicked".into(),
    })
}

fn prepare_one(
    store: &PreviewAssetStore,
    store_generation: u64,
    key: &TrackId,
    query: &str,
    helper: &Option<PathBuf>,
    ffmpeg: &Option<PathBuf>,
    task_token: &crate::runtime::task_registry::CancellationToken,
    progress: std::sync::Arc<dyn Fn(u8) + Send + Sync>,
) -> PreviewCompletion {
    let failed = |error: String| PreviewCompletion::Failed { key: key.0.clone(), error };
    let (Some(helper), Some(ffmpeg)) = (helper, ffmpeg) else { return failed("preview toolchain is unavailable".into()); };
    let source = if crate::download::workflows::validate_http_url(query).is_ok() || query.starts_with("ytsearch") || query.starts_with("scsearch") {
        query.to_owned()
    } else {
        // Give the managed helper an explicit provider query. The previous
        // best-effort web scrape could return a transient/blocked URL, adding
        // a second network failure surface before yt-dlp even resolved the
        // recommendation.
        format!("ytsearch1:{query}")
    };
    match prepare_preview_with_progress(store, &key.0, store_generation, &source, helper, ffmpeg, task_token, progress) {
        Ok(path) => PreviewCompletion::Prepared { key: key.0.clone(), path },
        Err(crate::preview::assets::AssetError::Failed(message)) => failed(message),
        Err(crate::preview::assets::AssetError::Timeout) => failed("recommendation preparation timed out".into()),
        Err(crate::preview::assets::AssetError::Cancelled) => failed("recommendation preparation was cancelled".into()),
        Err(crate::preview::assets::AssetError::StaleGeneration) => failed("recommendation session changed before preparation completed".into()),
        Err(error) => failed(format!("recommendation preparation failed: {error:?}")),
    }
}

impl AppState {
    fn invalidate_preview_without_restore(&self) {
        let active = self.preview_session.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref().is_some_and(|session| session.is_active());
        if !active { return; }
        let generation = self.next_generation().0;
        if let Some(session) = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            session.invalidate(generation);
        }
        self.cancel_preview_tasks();
        self.publish_preview_snapshot(generation);
    }

    fn cancel_preview_tasks(&self) {
        let keys: Vec<String> = self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        for key in keys { self.tasks.cancel_key(&key); }
        // The store generation is shared across focused preview and Discover.
        // Invalidating it while Discover owns active work would stale those
        // unrelated assets; task tokens already fence canceled preview jobs.
        let discover_active = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|mode| mode.is_active());
        if !discover_active {
            self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).begin_generation();
        }
    }

    fn preview_snapshot(&self) -> Option<PreviewSnapshot> {
        let session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
        session.as_ref().map(|session| PreviewSnapshot {
            generation: session.generation(),
            active: session.is_active(),
            current: session.current().map(|id| id.0.clone()),
            window: session.window().iter().map(|id| id.0.clone()).collect(),
            prepared: session.prepared_keys().into_iter().map(|id| id.0).collect(),
            unavailable: session.unavailable().iter().map(|id| id.0.clone()).collect(),
            cancelled: self.preview_cancelled.load(Ordering::Acquire),
            progress: session.progress().into_iter().map(|(key, percent)| crate::contracts::types::PreviewProgress { key: key.0, percent }).collect(),
        })
    }

    fn publish_preview_snapshot(&self, generation: u64) {
        if let Some(snapshot) = self.preview_snapshot() {
            self.publish(self.event(Generation(generation), Event::PreviewSnapshot { snapshot }));
        }
    }

    fn preview_snapshot_value(&self) -> Result<Value, ContractError> {
        self.preview_snapshot()
            .map(|snapshot| serde_json::to_value(snapshot).map_err(|error| ContractError::invalid(error.to_string())))
            .unwrap_or_else(|| {
                Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "no active preview session".into(),
                    retryable: false,
                })
            })
    }

    fn seed_matches(seed: &PreviewSeed, key: &str) -> bool {
        crate::preview::assets::safe_key(&format!("{}-{}", seed.artist.trim(), seed.title.trim()))
            .map(|candidate| candidate == key)
            .unwrap_or(false)
    }

    /// Resolution metadata for a recommendation key, taken from the preview
    /// session seeds first and the discover seeds second.
    fn seed_for(&self, key: &str) -> Option<PreviewSeed> {
        let found = self
            .preview_seeds
            .lock()
            .unwrap()
            .iter()
            .find(|seed| Self::seed_matches(seed, key))
            .cloned();
        if found.is_some() {
            return found;
        }
        self.discover_seeds
            .lock()
            .unwrap()
            .iter()
            .find(|seed| Self::seed_matches(seed, key))
            .cloned()
    }

    fn sanitize_name(value: &str) -> String {
        let cleaned: String = value
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_control() || matches!(c, '/' | '\\' | ':') { '-' } else { c }
            })
            .collect();
        if cleaned.is_empty() || cleaned == "." || cleaned == ".." { String::new() } else { cleaned }
    }

    /// The durable filename for a saved recommendation: the seed identity in
    /// a scannable M4A container, falling back to the key.
    fn save_filename(seed: Option<&PreviewSeed>, key: &str) -> String {
        if let Some(seed) = seed {
            let artist = Self::sanitize_name(seed.artist.trim());
            let title = Self::sanitize_name(seed.title.trim());
            if !artist.is_empty() && !title.is_empty() {
                let name = format!("{artist} - {title}.m4a");
                if std::path::Path::new(&name).file_name().and_then(|n| n.to_str()) == Some(name.as_str()) {
                    return name;
                }
            }
        }
        format!("{key}.m4a")
    }

    /// Starts Discover mode: captures the physical queue, adopts every
    /// recommendation whose asset is already staged, and keeps preparing the
    /// rolling window through the preview worker pipeline.
    fn discover_enable(&self, seeds: &[PreviewSeed]) -> Result<Value, ContractError> {
        if seeds.is_empty() {
            return Err(ContractError::invalid("no recommendations to play yet"));
        }
        let ids = Self::preview_ids(seeds)?;
        let (queue, index) = {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            if playback.current().is_none() {
                return Err(ContractError {
                    code: ErrorCode::Unavailable,
                    message: "Discover mode needs a playing track".into(),
                    retryable: false,
                });
            }
            (playback.queue().to_vec(), playback.current_index().unwrap_or(0))
        };
        let active = self
            .discover
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|mode| mode.is_active());
        if active {
            return self.discover_snapshot_value();
        }
        let audible = self.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let current_recommendation = audible.as_ref().filter(|id| ids.contains(id)).cloned();
        let pending_focus = if current_recommendation.is_none() {
            self.preview_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|session| session.is_active() && !session.is_prefetch())
                .and_then(|session| session.current().or_else(|| session.window().first()).cloned())
                .filter(|id| ids.contains(id))
        } else {
            None
        };
        *self.discover_seeds.lock().unwrap_or_else(|e| e.into_inner()) = seeds.to_vec();
        self.cancel_discover_tasks();
        let generation = self.next_generation().0;
        let mut mode = DiscoverMode::new_anchored(
            generation,
            queue.clone(),
            index,
            ids.clone(),
            current_recommendation.as_ref(),
            pending_focus.as_ref(),
        )
            .ok_or_else(|| ContractError::invalid("discover session could not start"))?;
        let ready: Vec<ReadyAsset> = {
            let store = self.preview_store.lock().unwrap_or_else(|e| e.into_inner());
            ids.iter()
                .filter_map(|id| {
                    let path = store.ready_path(&id.0).ok()?;
                    path.is_file().then_some(ReadyAsset { id: id.clone(), path })
                })
                .collect()
        };
        mode.enable();
        for asset in ready {
            let _ = mode.ready_asset(generation, asset);
        }
        let projected = mode.projected();
        *self.discover.lock().unwrap_or_else(|e| e.into_inner()) = Some(mode);
        self.spawn_discover_driver(generation);
        self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(projected.0, projected.1);
        self.publish_queue_snapshot();
        self.discover_refill(generation);
        self.publish_discover_snapshot(generation);
        self.discover_snapshot_value()
    }

    fn discover_disable(&self) -> Result<Value, ContractError> {
        let active = self
            .discover
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|mode| mode.is_active());
        if !active {
            // Keep the bridge response typed even when disabling an already
            // inactive session. This also makes restarting auto-discovery on
            // a new song deterministic.
            return self.discover_snapshot_value();
        }
        // Discovery changes queue policy only. Restoring the physical queue
        // must not reload the seed while a recommendation is still sounding.
        self.end_discover(true);
        self.discover_snapshot_value()
    }

    fn discover_advance(&self) -> Result<Value, ContractError> {
        let active = self
            .discover
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|mode| mode.is_active());
        if !active {
            return Err(ContractError {
                code: ErrorCode::NotFound,
                message: "no active discover session".into(),
                retryable: false,
            });
        }
        // Bind before branching: the guard from the if-let scrutinee would
        // stay held for the whole statement, deadlocking the re-lock inside
        // discover_track_started.
        let current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
        if let Some(current) = current {
            self.discover_track_started(&current);
        }
        self.discover_snapshot_value()
    }

    fn discover_select(&self, key: &TrackId) -> Result<Value, ContractError> {
        let (queue, index) = {
            let mut discover = self.discover.lock().unwrap_or_else(|e| e.into_inner());
            let mode = discover.as_mut().filter(|mode| mode.is_active()).ok_or_else(|| ContractError {
                code: ErrorCode::NotFound,
                message: "no active discover session".into(),
                retryable: false,
            })?;
            if !mode.recommendations().contains(key) {
                return Err(ContractError::invalid("selected recommendation is outside the discover session"));
            }
            let _ = mode.retry_asset(key);
            let queue = mode.projected_queue();
            let index = queue.iter().position(|id| id == key).ok_or_else(|| ContractError {
                code: ErrorCode::NotFound,
                message: "selected recommendation is unavailable".into(),
                retryable: true,
            })?;
            (queue, index)
        };
        #[cfg(target_os = "macos")]
        {
            let mut owner = self.playback_owner_lock();
            let playback_owner = Self::advance_playback_owner(&mut owner);
            self.tasks.cancel_key("playback-heartbeat");
            self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(queue, index);
            self.publish_queue_snapshot();
            let _ = self.start_current_track_with_owner(playback_owner)?;
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(queue, index);
            self.publish_queue_snapshot();
        }
        self.discover_snapshot_value()
    }

    /// Rolling window + handoff on natural playback movement. Called whenever
    /// a track starts through the player.
    fn discover_track_started(&self, track_id: &TrackId) {
        let generation = match self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(mode) if mode.is_active() => mode.generation(),
            _ => return,
        };
        let (queue, current_index) = {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            (playback.queue().to_vec(), playback.current_index())
        };
        // Bind the action before matching: the lock guard from the scrutinee
        // would otherwise stay held for the whole match, deadlocking the arms.
        let handoff = self
            .discover
            .lock()
            .unwrap()
            .as_mut()
            .map(|mode| {
                let action = mode.handoff(&queue, current_index, track_id);
                (action, mode.is_active())
            });
        match handoff {
            Some((DiscoverAction::Noop, _)) => {
                // A user-owned queue replaced the projection: end the session
                // without touching that queue.
                self.end_discover(false);
            }
            Some((action @ DiscoverAction::Restore { .. }, false)) => {
                // The projected recommendation block has reached a physical
                // library track. Restore at that track so its metadata and
                // artwork become authoritative before the next seed is read.
                self.apply_discover_action(Some(action));
                self.cancel_discover_tasks();
                self.publish_discover_snapshot(generation);
            }
            Some((DiscoverAction::Restore { .. }, true)) => {
                let prepared = self
                    .discover
                    .lock()
                    .unwrap()
                    .as_mut()
                    .map(|mode| mode.advance(track_id));
                if let Some(DiscoverAction::Prepare { id }) = prepared {
                    self.ensure_discover_prepared(generation, &id);
                }
                self.discover_refill(generation);
                self.discover_sync_queue();
                self.publish_discover_snapshot(generation);
            }
            _ => {}
        }
    }

    /// Ends the session. `restore` applies the captured physical queue when
    /// it is still the session owner; a user-replaced queue is left alone.
    /// The teardown (task cancellation, staged-file cleanup, disabled
    /// snapshot) runs even when a handoff already deactivated the session.
    fn end_discover(&self, restore: bool) {
        let Some(generation) = self
            .discover
            .lock()
            .unwrap()
            .as_ref()
            .map(|mode| mode.generation())
        else {
            return;
        };
        let active = self
            .discover
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|mode| mode.is_active());
        let action = if active {
            self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|mode| mode.disable(generation))
        } else {
            None
        };
        if restore && active {
            self.apply_discover_action(action);
        }
        self.cancel_discover_tasks();
        self.publish_discover_snapshot(generation);
    }

    /// Leaves discover mode for an explicit recommendation tap without
    /// deleting staged assets. The focused preview session can then adopt the
    /// files that were already downloaded by discover mode.
    fn handoff_discover_to_preview(&self) {
        let Some(generation) = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|mode| mode.generation()) else { return };
        let action = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|mode| mode.disable(generation));
        self.apply_discover_action(action);
        self.cancel_discover_tasks();
        self.publish_discover_snapshot(generation);
    }

    fn apply_discover_action(&self, action: Option<DiscoverAction>) {
        match action {
            Some(DiscoverAction::QueueChanged { queue, index }) => {
                let current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
                let index = current.as_ref().and_then(|id| queue.iter().position(|candidate| candidate == id)).unwrap_or(index);
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(queue, index);
                self.publish_queue_snapshot();
            }
            Some(DiscoverAction::Restore { queue, index }) => {
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(queue, index);
                self.publish_queue_snapshot();
            }
            _ => {}
        }
    }

    /// The discover driver applies worker completions while the session is
    /// still current, adopts staged assets into the queue, refills the
    /// rolling window, and publishes the snapshot after every transition.
    fn spawn_discover_driver(&self, generation: u64) {
        let (tx, rx) = std::sync::mpsc::channel::<PreviewCompletion>();
        *self.discover_completions.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let state = self.clone();
        let discover = self.discover.clone();
        let key = format!("discover-driver-{generation}");
        self.discover_tasks.lock().unwrap_or_else(|e| e.into_inner()).push(key.clone());
        let spec = self.generation(key, Generation(generation));
        let _ = self.submit(spec, move |task_token| {
            while !state.is_closing() && !task_token.is_cancelled() {
                let current = discover
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|mode| mode.is_active() && mode.generation() == generation);
                if !current {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(PreviewCompletion::Prepared { key, path }) => {
                        if !discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                            .is_some_and(|mode| mode.is_active() && mode.generation() == generation) { continue; }
                        state.finish_discover_task(generation, &key);
                        let action = discover.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|mode| {
                            mode.ready_asset(
                                generation,
                                ReadyAsset {
                                    id: TrackId(key.clone()),
                                    path,
                                },
                            )
                        });
                        match action {
                            Some(DiscoverAction::Prepare { id }) => state.ensure_discover_prepared(generation, &id),
                            _ => {}
                        }
                        state.discover_refill(generation);
                        state.discover_sync_queue();
                        state.publish_discover_snapshot(generation);
                        // If the transport is parked on this recommendation
                        // because it was still staging, start it now.
                        #[cfg(target_os = "macos")]
                        {
                            let target = TrackId(key);
                            let is_current = state.playback.lock().unwrap_or_else(|e| e.into_inner()).current() == Some(&target);
                            let not_playing = *state.playback_status.lock().unwrap_or_else(|e| e.into_inner())
                                != crate::contracts::types::PlaybackStatus::Playing;
                            let still_active = discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                                .is_some_and(|mode| mode.is_active() && mode.generation() == generation);
                            if still_active && is_current && not_playing {
                                let _ = state.start_current_track();
                            }
                        }
                    }
                    Ok(PreviewCompletion::Progress { .. }) => {
                        // Discover mode exposes aggregate readiness; progress
                        // is published by the focused preview driver.
                    }
                    Ok(PreviewCompletion::Failed { key, error }) => {
                        if !discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                            .is_some_and(|mode| mode.is_active() && mode.generation() == generation) { continue; }
                        state.finish_discover_task(generation, &key);
                        eprintln!("[luno-discover] preparation failed for {key}: {error}");
                        let id = TrackId::new(key.clone()).unwrap_or_else(|_| TrackId(key.clone()));
                        let failed_was_current = state.playback.lock().unwrap_or_else(|e| e.into_inner()).current() == Some(&id);
                        {
                            let mut mode = discover.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(mode) = mode.as_mut() {
                                let _ = mode.failed_asset(generation, &id);
                            }
                        }
                        // Remove the failed id from the transport projection,
                        // preserve the audible identity when possible, and
                        // continue preparing the rest of the rolling window.
                        state.discover_sync_queue();
                        state.discover_refill(generation);
                        state.publish_discover_snapshot(generation);
                        #[cfg(target_os = "macos")]
                        if failed_was_current && discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                            .is_some_and(|mode| mode.is_active() && mode.generation() == generation) {
                            let _ = state.start_current_track();
                        }
                    }
                    Err(_) => {}
                }
            }
        });
    }

    /// Applies the current queue projection when it changed; the projection
    /// is always rebuilt from the captured physical queue so restoration
    /// stays exact.
    fn discover_sync_queue(&self) {
        let audible = self.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let changed = {
            let discover = self.discover.lock().unwrap_or_else(|e| e.into_inner());
            let Some(mode) = discover.as_ref().filter(|mode| mode.is_active()) else { return };
            let projected = mode.projected();
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            let live = playback.queue().to_vec();
            let live_index = playback.current_index();
            let live_current = playback.current().cloned();
            drop(playback);
            // Readiness and rolling-window changes may rebuild the queue while
            // playback is inside the recommendation block. Prefer the audible
            // recommendation after a focused preview starts; otherwise keep
            // the live queue item (which may be a physical playlist track).
            let live_is_selected_recommendation = live_current.as_ref()
                .is_some_and(|current| mode.recommendations().contains(current));
            let audible_is_current_recommendation = audible.as_ref()
                .is_some_and(|audible| mode.current_recommendation() == Some(audible));
            let current_identity = if live_is_selected_recommendation { live_current.as_ref() }
                else if audible_is_current_recommendation { audible.as_ref() }
                else { live_current.as_ref() };
            let index = current_identity
                .and_then(|current| projected.0.iter().position(|id| id == current))
                .unwrap_or(projected.1);
            if projected.0 != live || Some(index) != live_index {
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(projected.0, index);
                true
            } else {
                false
            }
        };
        if changed {
            self.publish_queue_snapshot();
        }
    }

    /// Registers staged assets discovered on disk and raises the first
    /// missing recommendation; worker completions re-trigger the refill so
    /// the window keeps rolling under load.
    fn discover_refill(&self, generation: u64) {
        let ids: Vec<TrackId> = self
            .discover
            .lock()
            .unwrap()
            .as_ref()
            .filter(|mode| mode.is_active() && mode.generation() == generation)
            .map(|mode| mode.preparation_window().to_vec())
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        let staged: Vec<(TrackId, PathBuf)> = {
            let store = self.preview_store.lock().unwrap_or_else(|e| e.into_inner());
            ids.iter()
                .filter_map(|id| {
                    let path = store.ready_path(&id.0).ok()?;
                    path.is_file().then_some((id.clone(), path))
                })
                .collect()
        };
        let mut raise: Option<TrackId> = None;
        {
            let mut discover = self.discover.lock().unwrap_or_else(|e| e.into_inner());
            let Some(mode) = discover.as_mut().filter(|mode| mode.is_active() && mode.generation() == generation) else { return };
            for id in &ids {
                if mode.path_for(id).is_some() {
                    continue;
                }
                if mode.is_failed(id) {
                    continue;
                }
                if let Some((_, path)) = staged.iter().find(|(staged_id, _)| staged_id == id) {
                    let _ = mode.ready_asset(generation, ReadyAsset { id: id.clone(), path: path.clone() });
                    continue;
                }
                if raise.is_none() {
                    raise = Some(id.clone());
                }
            }
        }
        if let Some(id) = raise {
            self.ensure_discover_prepared(generation, &id);
        }
    }

    /// Preview preparation remains the single owner for its tapped/prefetch
    /// window while Discovery is active. Mirror its terminal result into the
    /// transport projection so the two modes share work instead of racing the
    /// same asset through separate helpers.
    fn adopt_preview_asset_for_discover(&self, key: &str, path: PathBuf) {
        let Some(generation) = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .filter(|mode| mode.is_active())
            .map(|mode| mode.generation()) else { return };
        if let Ok(id) = TrackId::new(key) {
            let action = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|mode| {
                mode.ready_asset(generation, ReadyAsset { id: id.clone(), path })
            });
            if let Some(action) = action {
                self.apply_discover_action(Some(action));
            }
            self.discover_refill(generation);
            self.discover_sync_queue();
            self.publish_discover_snapshot(generation);
            #[cfg(target_os = "macos")]
            {
                let is_current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current() == Some(&id);
                let not_playing = *self.playback_status.lock().unwrap_or_else(|e| e.into_inner())
                    != crate::contracts::types::PlaybackStatus::Playing;
                if is_current && not_playing { let _ = self.start_current_track(); }
            }
        }
    }

    fn mark_preview_asset_failed_in_discover(&self, key: &str) {
        let Some(generation) = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .filter(|mode| mode.is_active())
            .map(|mode| mode.generation()) else { return };
        let id = TrackId::new(key.to_owned()).unwrap_or_else(|_| TrackId(key.to_owned()));
        let failed_was_current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current() == Some(&id);
        {
            let mut discover = self.discover.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mode) = discover.as_mut() {
                let _ = mode.failed_asset(generation, &id);
            }
        }
        self.discover_sync_queue();
        self.discover_refill(generation);
        self.publish_discover_snapshot(generation);
        #[cfg(target_os = "macos")]
        if failed_was_current { let _ = self.start_current_track(); }
    }

    fn ensure_discover_prepared(&self, generation: u64, key: &TrackId) {
        if !self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .is_some_and(|mode| mode.is_active() && mode.generation() == generation) {
            return;
        }
        // Discover and focused preview share the same private asset store.
        // Adopt a published file before starting a second helper when a
        // handoff raced the completion event.
        let existing = self
            .preview_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ready_path(&key.0)
            .ok()
            .filter(|path| path.is_file());
        if let Some(path) = existing {
            let action = self
                .discover
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .map(|mode| mode.ready_asset(generation, ReadyAsset { id: key.clone(), path }))
                .unwrap_or(DiscoverAction::Noop);
            self.apply_discover_action(Some(action));
            self.discover_sync_queue();
            self.publish_discover_snapshot(generation);
            #[cfg(target_os = "macos")]
            {
                let is_current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current() == Some(key);
                let not_playing = *self.playback_status.lock().unwrap_or_else(|e| e.into_inner())
                    != crate::contracts::types::PlaybackStatus::Playing;
                if is_current && not_playing { let _ = self.start_current_track(); }
            }
            return;
        }
        let preview_owns_work = {
            let session = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
            let tasks = self.preview_tasks.lock().unwrap_or_else(|e| e.into_inner());
            session.as_ref().is_some_and(|session| Self::preview_session_owns_discover_work(session, &tasks, key))
        };
        if preview_owns_work {
            return;
        }
        let Some(query) = self.seed_for(&key.0) else { return };
        let query = format!("{} {}", query.artist.trim(), query.title.trim());
        let task_key = format!("discover-{generation}-{}", key.0);
        {
            let mut raised = self.discover_tasks.lock().unwrap_or_else(|e| e.into_inner());
            if raised.iter().any(|task| task == &task_key) {
                return;
            }
            raised.push(task_key.clone());
        }
        let state = self.clone();
        let store = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let store_generation = self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).current_generation();
        let helper = self.preview_helper.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let ffmpeg = self.preview_ffmpeg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let key_for_task = key.clone();
        let generation_capture = generation;
        let sender = self.discover_completions.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let spec = self.generation(task_key.clone(), Generation(generation));
        let task_key_for_worker = task_key.clone();
        let submitted = self.submit(spec, move |task_token| {
            let progress_sender = sender.clone();
            let progress_key = key_for_task.0.clone();
            let progress = std::sync::Arc::new(move |percent| { if let Some(sender) = &progress_sender { let _ = sender.send(PreviewCompletion::Progress { key: progress_key.clone(), percent }); } });
            let completion = prepare_one(
                &store,
                store_generation,
                &key_for_task,
                &query,
                &helper,
                &ffmpeg,
                &task_token,
                progress,
            );
            if let Some(sender) = sender {
                let current = state
                    .tasks
                    .is_current(&TaskSpec::new(&task_key_for_worker, Generation(generation_capture), None));
                if current { let _ = sender.send(completion); }
            }
        });
        if submitted.is_err() {
            self.discover_tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|task| task != &task_key);
            if let Some(sender) = self.discover_completions.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let _ = sender.send(PreviewCompletion::Failed { key: key.0.clone(), error: "discover task could not be scheduled".into() });
            }
        }
    }

    fn preview_session_owns_discover_work(session: &PreviewSession, tasks: &[String], key: &TrackId) -> bool {
        if !session.is_active() || session.is_prepared(key) || session.unavailable().contains(key) {
            return false;
        }
        let helper_key = format!("preview-{}-{}", session.generation(), key.0);
        session.window().contains(key) || tasks.iter().any(|task| task == &helper_key)
    }

    fn finish_discover_task(&self, generation: u64, key: &str) {
        let task_key = format!("discover-{generation}-{key}");
        self.discover_tasks.lock().unwrap_or_else(|e| e.into_inner()).retain(|task| task != &task_key);
    }

    fn cancel_discover_tasks(&self) {
        let keys: Vec<String> = self.discover_tasks.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        for key in keys {
            self.tasks.cancel_key(&key);
        }
        // Preview and Discover share this store generation. Preserve preview
        // workers across a queue-policy toggle; canceled Discover task tokens
        // reject their own late completions.
        let preview_active = self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|session| session.is_active());
        if !preview_active {
            self.preview_store.lock().unwrap_or_else(|e| e.into_inner()).begin_generation();
        }
        *self.discover_completions.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn discover_snapshot(&self) -> Option<DiscoverSnapshot> {
        self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|mode| DiscoverSnapshot {
            generation: mode.generation(),
            enabled: mode.is_active(),
            window: mode.recommendations().iter().map(|id| id.0.clone()).collect(),
            ready: mode.ready_count(),
            queued: mode.queued_assets().len(),
            prepared: mode.prepared_keys().into_iter().map(|id| id.0).collect(),
            unavailable: mode.failed_keys().into_iter().map(|id| id.0).collect(),
        })
    }

    fn publish_discover_snapshot(&self, generation: u64) {
        if let Some(snapshot) = self.discover_snapshot() {
            self.publish(self.event(Generation(generation), Event::DiscoverSnapshot { snapshot }));
        }
    }

    fn discover_snapshot_value(&self) -> Result<Value, ContractError> {
        self.discover_snapshot()
            .map(|snapshot| {
                serde_json::to_value(snapshot).map_err(|error| ContractError::invalid(error.to_string()))
            })
            .unwrap_or_else(|| {
                Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "no discover session".into(),
                    retryable: false,
                })
            })
    }

    /// Explicit save-to-playlist: an already-present file is reported as saved,
    /// everything else queues a DURABLE DOWNLOAD through the configured
    /// downloader. Staged previews are never promoted — they are disposable
    /// ADTS transcodes without cover art or tags, so promoting them produced
    /// artless library files (the "saved recommendations lose their artwork"
    /// regression). Duplicate requests for the same key are rejected while one
    /// is in flight.
    fn save_preview(&self, key: &TrackId, playlist_id: &PlaylistId) -> Result<Value, ContractError> {
        let known_directory = self
            .library
            .lock()
            .unwrap()
            .playlists
            .iter()
            .find(|playlist| &playlist.id == playlist_id)
            .map(|playlist| playlist.path.clone().map(PathBuf::from));
        let known_playlist = known_directory.is_some();
        let directory = match known_directory {
            Some(Some(directory)) => directory,
            Some(None) | None => {
                // Create-new + save is intentionally one frontend gesture.
                // The folder exists before the asynchronous library rescan
                // publishes it, so safely resolve that just-created stable id
                // instead of racing the snapshot and returning "not found".
                let name = playlist_id.0.strip_prefix("playlist:").ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "playlist not found".into(), retryable: false })?;
                if Self::sanitize_name(name) != name || name.eq_ignore_ascii_case("unsorted") {
                    return Err(ContractError::invalid("playlist is unavailable"));
                }
                let root = self.playlist_mutation_root()?;
                let candidate = root.join(name);
                let canonical = std::fs::canonicalize(&candidate).map_err(|_| ContractError {
                    code: if known_playlist { ErrorCode::InvalidRequest } else { ErrorCode::NotFound },
                    message: if known_playlist { "playlist has no directory".into() } else { "playlist not found".into() },
                    retryable: !known_playlist,
                })?;
                if !canonical.starts_with(&root) || !canonical.is_dir() { return Err(ContractError::invalid("playlist is unavailable")); }
                canonical
            }
        };
        {
            let mut in_flight = self.save_in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if in_flight.contains(key) {
                return Err(ContractError::invalid(
                    "a save for this recommendation is already in progress",
                ));
            }
            in_flight.insert(key.clone());
        }
        let seed = self.seed_for(&key.0);
        let filename = Self::save_filename(seed.as_ref(), &key.0);
        let query = seed
            .map(|seed| {
                let artist = seed.artist.trim();
                let title = seed.title.trim();
                if artist.is_empty() && title.is_empty() {
                    String::new()
                } else if artist.is_empty() {
                    format!("ytsearch1:{title}")
                } else if title.is_empty() {
                    format!("ytsearch1:{artist}")
                } else {
                    format!("ytsearch1:{artist} {title}")
                }
            })
            .unwrap_or_default();
        // A saved recommendation must be a LIBRARY download, never a promoted
        // preview. Only the production helper embeds the thumbnail and metadata
        // (`--embed-thumbnail` in `resources/bin/luno-download-helper`) and
        // normalizes loudness, so this is the only path that can produce a file
        // the library can show artwork and tags for.
        let target = directory.join(&filename);
        if target.is_file() {
            if let Err(error) = crate::download::promotion::validate_output(&target, crate::download::promotion::Validation::audio()) {
                self.save_in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
                return Err(ContractError {
                    code: ErrorCode::InvalidRequest,
                    message: format!("existing playlist file is not usable audio: {error:?}"),
                    retryable: false,
                });
            }
            self.save_in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
            self.publish(self.event(Generation(self.next_generation().0), Event::SaveState {
                state: SaveState {
                    key: key.clone(),
                    playlist_id: playlist_id.clone(),
                    state: SaveStateKind::Saved,
                    already_saved: true,
                    path: Some(target.display().to_string()),
                    job_id: None,
                    error: None,
                },
            }));
            return Ok(serde_json::json!({
                "key": key.0,
                "playlist_id": playlist_id.0,
                "state": "saved",
            }));
        }
        let helper = self.bundle_helper.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| {
            self.save_in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
            ContractError {
                code: ErrorCode::Unavailable,
                message: "no downloader configured to save this recommendation".into(),
                retryable: true,
            }
        })?;
        let job_id = JobId(format!("save-{}", key.0));
        self.pending_download_saves.lock().unwrap_or_else(|e| e.into_inner()).insert(job_id.0.clone(), (key.clone(), playlist_id.clone(), target.clone()));
        if let Err(error) = self.start_download(job_id.clone(), target.clone(), helper, query) {
            self.pending_download_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&job_id.0);
            self.save_in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
            return Err(error);
        }
        self.publish(self.event(Generation(self.next_generation().0), Event::SaveState {
            state: SaveState {
                key: key.clone(),
                playlist_id: playlist_id.clone(),
                state: SaveStateKind::Queued,
                already_saved: false,
                path: Some(target.display().to_string()),
                job_id: Some(job_id),
                error: None,
            },
        }));
        Ok(serde_json::json!({
            "key": key.0,
            "playlist_id": playlist_id.0,
            "state": "queued",
        }))
    }
    pub fn root_statuses(&self) -> Vec<RootStatus> {
        self.root_statuses.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn set_scan_roots(&self, roots: Vec<PathBuf>) {
        *self.roots.lock().unwrap_or_else(|e| e.into_inner()) = roots;
    }
    pub fn set_bundle_helper(&self, helper: Option<PathBuf>) {
        *self.bundle_helper.lock().unwrap_or_else(|e| e.into_inner()) = helper;
    }
    /// Locate the bundled yt-dlp binary beside the download helper. Used for
    /// best-effort metadata probes; absence is not fatal.
    fn discover_ytdlp(&self) -> Result<PathBuf, String> {
        let helper = self
            .bundle_helper
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "bundled download helper is not configured".to_string())?;
        let managed_dir = helper.parent().map(PathBuf::from);
        crate::process::executables::discover(
            crate::process::executables::ExecutableKind::YtDlp,
            managed_dir.as_deref(),
        )
        .map_err(|error| error.to_string())
    }
    /// Test/embedding seam: marks a track as the current playback position
    /// without opening the audio device. Mirrors the real play path so the
    /// Discover advance/handoff wiring is exercised identically.
    pub fn set_playing(&self, track_id: TrackId, context: Vec<TrackId>) {
        self.playback.lock().unwrap_or_else(|e| e.into_inner()).play_with_context(track_id.clone(), context);
        self.playback.lock().unwrap_or_else(|e| e.into_inner()).record_started(track_id.clone(), false);
        self.discover_track_started(&track_id);
        self.publish_queue_snapshot();
    }
    pub fn scan_roots(&self) -> Vec<PathBuf> {
        self.roots.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    /// Current master volume (0..=1), seeded by settings on load.
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Acquire))
    }

    pub fn favorite_paths(&self) -> Vec<String> {
        self.favorites
            .lock()
            .unwrap()
            .paths()
            .map(str::to_owned)
            .collect()
    }
    pub fn set_favorite_path(&self, path: impl AsRef<std::path::Path>) {
        self.favorites.lock().unwrap_or_else(|e| e.into_inner()).set(path, true);
    }
    pub fn prune_favorites(&self) {
        let paths = self
            .track_paths
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        self.favorites.lock().unwrap_or_else(|e| e.into_inner()).project(paths);
    }
    pub fn pending_events(&self) -> Vec<EventEnvelope> {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    /// Test and integration accessor for the buffered event queue.
    pub fn events(&self) -> Vec<EventEnvelope> {
        self.pending_events()
    }
    pub fn acknowledge_event(&self, event_id: &str) {
        self.events
            .lock()
            .unwrap()
            .retain(|event| event.event_id != event_id);
    }
    pub fn delivery_failure(&self) -> Option<ContractError> {
        self.delivery_failure.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    /// Drain pending events through `deliver`.
    ///
    /// Delivery is single-consumer and in event-id order. Crucially it runs
    /// WITHOUT the `publication` lock: publishing (id allocation and ordering)
    /// must never wait for the webview to accept an event, or a busy webview
    /// makes Pause/Next/Previous feel laggy. Transport keeps the playback
    /// owner lock while it publishes, so a sink call under that lock would put
    /// IPC latency directly on the transport path (2026-11-20 complaint).
    pub fn drain_events<F>(&self, deliver: F) -> Result<bool, String>
    where
        F: Fn(&EventEnvelope) -> Result<(), String>,
    {
        self.pump_events(&deliver)
    }

    /// Single-consumer delivery pump. Returns `Ok(false)` when another thread
    /// already owns the drain (that owner re-checks the queue before it exits,
    /// so a concurrent publish is never stranded).
    fn pump_events(&self, deliver: &dyn Fn(&EventEnvelope) -> Result<(), String>) -> Result<bool, String> {
        if self.event_draining.swap(true, Ordering::AcqRel) {
            return Ok(false);
        }
        loop {
            let claimed = coalesce_backlog(std::mem::take(
                &mut *self.events.lock().unwrap_or_else(|e| e.into_inner()),
            ));
            if claimed.is_empty() {
                self.event_draining.store(false, Ordering::Release);
                // A publisher may have queued after our claim but before the
                // store; it saw `draining` set and skipped its own pump.
                if self.events.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                    return Ok(true);
                }
                if self.event_draining
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    // Another thread owns the drain and will pick it up.
                    return Ok(true);
                }
                continue;
            }
            *self.event_in_flight.lock().unwrap_or_else(|e| e.into_inner()) = claimed.len();
            let mut failed_at = None;
            let mut error = None;
            for (index, event) in claimed.iter().enumerate() {
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| deliver(event)));
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(message)) => {
                        failed_at = Some(index);
                        error = Some(message);
                        break;
                    }
                    Err(_) => {
                        failed_at = Some(index);
                        error = Some("event delivery panicked".into());
                        break;
                    }
                }
            }
            *self.event_in_flight.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            if let Some(index) = failed_at {
                self.requeue_failed_locked(&claimed[index..]);
                self.queue_delivery_error();
                self.event_draining.store(false, Ordering::Release);
                return Err(error.unwrap_or_else(|| "event delivery failed".into()));
            }
        }
    }

    fn requeue_failed_locked(&self, failed: &[EventEnvelope]) {
        if failed.is_empty() {
            return;
        }
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        events.splice(0..0, failed.iter().cloned());
        sort_events(&mut events);
    }

    /// Keep one delivery failure visible without letting a dead webview turn
    /// every later event into a second error and an unbounded backlog.
    fn queue_delivery_error(&self) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if events
            .iter()
            .any(|event| crate::contracts::is_delivery_error_event_id(&event.event_id))
        {
            return;
        }
        let failure = ContractError {
            code: ErrorCode::Internal,
            message: "backend event delivery failed".into(),
            retryable: true,
        };
        let Ok(failure_id) = self.next_delivery_error.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |current| {
                current
                    .checked_add(1)
                    .filter(|next| *next <= MAX_SAFE_EVENT_ID)
            },
        ) else {
            *self.delivery_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(failure);
            return;
        };
        events.push(EventEnvelope {
            version: CONTRACT_VERSION,
            event_id: format!("delivery-error-{}", failure_id + 1),
            generation: Generation(0),
            job_id: None,
            session_id: None,
            event: Event::Error { error: failure },
        });
        sort_events(&mut events);
    }

    fn event(&self, generation: Generation, event: Event) -> EventEnvelope {
        let _publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        self.event_locked(generation, event)
    }

    /// Releases an allocated ID when an event is abandoned before publication.
    pub fn discard_event(&self, event_id: &str) {
        let Some(id) = event_id
            .strip_prefix("event-")
            .and_then(|value| value.parse::<u64>().ok())
        else {
            return;
        };
        let _publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        if self.allocated_events.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
            self.unpublished.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            self.skipped_publications.lock().unwrap_or_else(|e| e.into_inner()).insert(id);
            self.publish_ready_locked();
        }
    }

    fn event_locked(&self, generation: Generation, event: Event) -> EventEnvelope {
        let id = self
            .next_event
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(1)
                    .filter(|next| *next <= MAX_SAFE_EVENT_ID)
            })
            .expect("event ID space exhausted")
            + 1;
        self.allocated_events.lock().unwrap_or_else(|e| e.into_inner()).insert(id);
        EventEnvelope {
            version: CONTRACT_VERSION,
            event_id: format!("event-{id}"),
            generation,
            job_id: None,
            session_id: None,
            event,
        }
    }
    pub fn set_event_sink(
        &self,
        sink: StdArc<dyn Fn(EventEnvelope) -> Result<(), String> + Send + Sync>,
    ) {
        *self.event_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        self.replayed_events.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // A fresh webview has seen nothing yet: the next playback snapshot
        // must carry the authoritative queue again.
        self.queue_revision_published.store(0, Ordering::Release);
    }
    /// Replay the latest state/control envelopes after a listener has started.
    pub fn replay_latest(&self) {
        let Some(sink) = self.event_sink.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        {
            let _publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
            for envelope in [
                self.latest_snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                self.latest_control.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            ]
            .into_iter()
            .flatten()
            {
                let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
                let mut replayed = self.replayed_events.lock().unwrap_or_else(|e| e.into_inner());
                if !events
                    .iter()
                    .any(|pending| pending.event_id == envelope.event_id)
                    && !replayed.contains(&envelope.event_id)
                {
                    let event_id = envelope.event_id.clone();
                    events.push(envelope);
                    sort_events(&mut events);
                    replayed.insert(event_id);
                } else if events
                    .iter()
                    .any(|pending| pending.event_id == envelope.event_id)
                {
                    replayed.insert(envelope.event_id.clone());
                }
            }
        }
        // A webview that reloads keeps the backend alive but has seen no
        // playback state. No queue revision is owed to it, and a stopped
        // player has no heartbeat to correct that, so replay a fresh snapshot
        // that carries the queue whenever one exists.
        let queue_pending = !self.playback.lock().unwrap_or_else(|e| e.into_inner()).queue().is_empty();
        if queue_pending {
            self.rearm_queue_publication();
        }
        let _ = self.drain_events(|event| sink(event.clone()));
    }
    /// Force the next playback snapshot to carry the queue again.
    fn rearm_queue_publication(&self) {
        self.queue_revision_published.store(0, Ordering::Release);
        self.publish_queue_snapshot();
    }
    /// Own the event sink from a dedicated thread. Publishers only enqueue, so
    /// transport never waits for the webview; this pump is the single delivery
    /// consumer. Idempotent.
    pub fn start_event_delivery_pump(&self) {
        if self.event_pump_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let state = self.clone();
        let spawned = std::thread::Builder::new()
            .name("luno-event-pump".into())
            .spawn(move || {
                while !state.event_delivery_stopped() {
                    // The pump is now the only delivery consumer, so a panic
                    // anywhere in one iteration must not kill the loop and
                    // silently freeze every UI update until restart.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let has_sink = state.event_sink.lock().unwrap_or_else(|e| e.into_inner()).is_some();
                        if has_sink {
                            let _ = state.pump_events(&|event| state.deliver_to_sink(event));
                        }
                        // Durable listening counts are written here, never on a
                        // transport command's thread.
                        let requested = state.stats_flush_requested.swap(false, Ordering::AcqRel);
                        let flush_started = std::time::Instant::now();
                        state.flush_play_statistics(requested);
                        if flush_started.elapsed() > std::time::Duration::from_millis(250) {
                            crate::diagnostics::record(&format!("slow stats persistence {:?}", flush_started.elapsed()));
                        }
                    }));
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            });
        if spawned.is_err() {
            self.event_pump_started.store(false, Ordering::Release);
        }
    }

    pub fn stop_event_delivery(&self) {
        self.event_retry_stopped.store(true, Ordering::Release);
    }
    pub fn event_delivery_stopped(&self) -> bool {
        self.event_retry_stopped.load(Ordering::Acquire)
    }
    pub fn set_provider_metadata(&self, path: PathBuf, metadata: TrackMetadata) {
        self.provider_metadata
            .lock()
            .unwrap()
            .insert(path, metadata);
    }

    /// Publish allocates the ordered slot and enqueues. It NEVER delivers: the
    /// sink pump (`start_event_delivery_pump`, plus the drain after each
    /// command in `main.rs`) is the single delivery consumer. A publisher that
    /// delivered would block on the webview's backlog.
    pub fn publish(&self, envelope: EventEnvelope) {
        self.enqueue_event(envelope);
    }

    /// Ordered-queue bookkeeping only. Never calls the sink.
    fn enqueue_event(&self, envelope: EventEnvelope) {
        let _publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        let id = envelope
            .event_id
            .strip_prefix("event-")
            .and_then(|value| value.parse::<u64>().ok())
            .expect("internal event IDs are numeric");
        self.unpublished.lock().unwrap_or_else(|e| e.into_inner()).insert(id, envelope);
        self.publish_ready_locked();
    }

    fn deliver_to_sink(&self, event: &EventEnvelope) -> Result<(), String> {
        let sink = self.event_sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let started = std::time::Instant::now();
        let result = match sink {
            Some(sink) => sink(event.clone()),
            None => Ok(()),
        };
        if started.elapsed() > std::time::Duration::from_millis(50) {
            crate::diagnostics::record(&format!("slow event emit {:?} ({:?})", started.elapsed(), std::mem::discriminant(&event.event)));
        }
        result
    }

    fn publish_ready_locked(&self) {
        loop {
            let next = self.next_publish.load(Ordering::Acquire);
            if self.skipped_publications.lock().unwrap_or_else(|e| e.into_inner()).remove(&next) {
                self.next_publish.fetch_add(1, Ordering::Release);
                continue;
            }
            let Some(envelope) = self.unpublished.lock().unwrap_or_else(|e| e.into_inner()).remove(&next) else {
                break;
            };
            self.allocated_events.lock().unwrap_or_else(|e| e.into_inner()).remove(&next);
            self.next_publish.fetch_add(1, Ordering::Release);
            self.record_and_enqueue_locked(envelope);
        }
    }

    /// Bookkeeping only: caches the latest snapshot/control envelope and
    /// enqueues in ID order. Never calls the sink (delivery happens outside
    /// the publication lock in `pump_events`).
    fn record_and_enqueue_locked(&self, envelope: EventEnvelope) {
        if matches!(&envelope.event, Event::LibrarySnapshot { .. }) {
            *self.latest_snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some(envelope.clone());
        } else if let Event::TrackFavoriteChanged { track_id, favorite } = &envelope.event {
            let mut latest = self.latest_snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snapshot_envelope) = latest.as_mut().filter(|snapshot| snapshot.generation == envelope.generation) {
                if let Event::LibrarySnapshot { snapshot } = &mut snapshot_envelope.event {
                    if let Some(track) = snapshot.tracks.iter_mut().find(|track| track.id == *track_id) {
                        track.favorite = *favorite;
                    }
                }
            }
        }
        if matches!(&envelope.event, Event::Shutdown { .. }) {
            *self.latest_control.lock().unwrap_or_else(|e| e.into_inner()) = Some(envelope.clone());
        }
        self.queue_event_locked(envelope);
    }

    fn queue_event_locked(&self, envelope: EventEnvelope) {
        let mut events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        events.push(envelope);
        sort_events(&mut events);
        clamp_pending_events(&mut events);
    }
    pub fn next_generation(&self) -> Generation {
        Generation(self.next_generation.fetch_add(1, Ordering::Relaxed) + 1)
    }
    pub fn scan_async(&self) -> Result<Generation, SpawnError> {
        self.scan_async_with(|roots, token| {
            if token.is_cancelled() {
                return ScanOutcome {
                    playlists: BTreeMap::new(),
                    roots: Vec::new(),
                    errors: Vec::new(),
                };
            }
            crate::library::scanner::scan_library_with_cancel(roots, &OsFileSystem, || token.is_cancelled())
        })
    }

    /// Schedule a real task-registry scan while keeping refresh requests
    /// deterministic: one active scan and one deferred follow-up.
    pub fn scan_async_with<F>(&self, work: F) -> Result<Generation, SpawnError>
    where
        F: Fn(&[PathBuf], CancellationToken) -> ScanOutcome + Send + Sync + 'static,
    {
        let work = Arc::new(work);
        {
            let mut scan = self.scan.lock().unwrap_or_else(|e| e.into_inner());
            if scan.active {
                scan.pending = Some(work);
                return Ok(Generation(self.next_generation.load(Ordering::Acquire)));
            }
            scan.active = true;
        }
        self.start_scan(work)
    }

    fn start_scan(&self, work: ScanWork) -> Result<Generation, SpawnError> {
        let generation = self.next_generation();
        let spec = self.generation("library-scan", generation);
        let state = self.clone();
        let roots = self.roots.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let result = self.submit(spec.clone(), move |token| {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let outcome = work(&roots, token.clone());
                if !token.is_cancelled() {
                    state.publish_scan_result_if_current(&spec, generation, outcome);
                }
            }));
            match outcome {
                Ok(()) => state.finish_scan(token.is_cancelled() || state.is_closing()),
                Err(panic) => {
                    state.finish_scan(true);
                    std::panic::resume_unwind(panic);
                }
            }
        });
        if result.is_err() {
            let mut scan = self.scan.lock().unwrap_or_else(|e| e.into_inner());
            scan.active = false;
            scan.pending = None;
        }
        result.map(|_| generation)
    }

    fn finish_scan(&self, discard_pending: bool) {
        let pending = {
            let mut scan = self.scan.lock().unwrap_or_else(|e| e.into_inner());
            if discard_pending || self.is_closing() {
                scan.active = false;
                scan.pending = None;
                None
            } else {
                scan.pending.take().or_else(|| {
                    scan.active = false;
                    None
                })
            }
        };
        if let Some(work) = pending {
            if self.start_scan(work).is_err() {
                let mut scan = self.scan.lock().unwrap_or_else(|e| e.into_inner());
                scan.active = false;
                scan.pending = None;
            }
        }
    }

    pub fn publish_scan_result_if_current(
        &self,
        spec: &TaskSpec,
        generation: Generation,
        outcome: ScanOutcome,
    ) -> bool {
        if spec.generation != generation || !self.publish_allowed(spec) {
            return false;
        }
        self.publish_scan_outcome(generation, outcome);
        true
    }

    fn publish_scan_outcome(&self, generation: Generation, outcome: ScanOutcome) {
        let statuses: Vec<_> = outcome
            .roots
            .iter()
            .map(|(_, status)| match status {
                crate::library::scanner::RootStatus::Scanned => RootStatus::Scanned,
                crate::library::scanner::RootStatus::Missing => RootStatus::Missing,
                crate::library::scanner::RootStatus::Inaccessible => RootStatus::Inaccessible,
            })
            .collect();
        *self.root_statuses.lock().unwrap_or_else(|e| e.into_inner()) = statuses.clone();
        // A scan that could not read ANY root (transient unmount, network
        // volume asleep, permission hiccup) must never blank a non-empty
        // library. Keep the previous snapshot and surface the condition as an
        // error instead of publishing empty state.
        let all_roots_unreadable = !statuses.is_empty()
            && statuses.iter().all(|status| !matches!(status, RootStatus::Scanned));
        if all_roots_unreadable {
            let had_tracks = !self.library.lock().unwrap_or_else(|e| e.into_inner()).tracks.is_empty();
            if had_tracks {
                let mut error = self.event(
                    generation,
                    Event::Error {
                        error: ContractError {
                            code: ErrorCode::Internal,
                            message: "library root(s) unavailable; keeping previous library".into(),
                            retryable: true,
                        },
                    },
                );
                error.job_id = Some(JobId("library-scan".into()));
                self.publish(error);
                return;
            }
        }
        for (root_index, status) in statuses.iter().copied().enumerate() {
            let mut event = self.event(generation, Event::LibraryRootStatus { root_index, status });
            event.job_id = Some(JobId("library-scan".into()));
            self.publish(event);
            if !matches!(status, RootStatus::Scanned) {
                let mut error = self.event(
                    generation,
                    Event::Error {
                        error: ContractError {
                            code: ErrorCode::Internal,
                            message: "library root could not be scanned".into(),
                            retryable: true,
                        },
                    },
                );
                error.job_id = Some(JobId("library-scan".into()));
                self.publish(error);
            }
        }
        let complete_roots = outcome.roots
            .iter()
            .enumerate()
            .filter(|(index, (_, status))| {
                matches!(status, crate::library::scanner::RootStatus::Scanned)
                    && !outcome.errors.iter().any(|issue| issue.root_index == *index)
            })
            .map(|(_, (root, _))| root.clone())
            .collect::<BTreeSet<_>>();
        for issue in outcome.errors {
            let scope = issue
                .playlist
                .map_or_else(|| "root".into(), |playlist| format!("playlist {playlist}"));
            let root_path = outcome
                .roots
                .get(issue.root_index)
                .map(|(path, _)| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            let detail = issue.message.replace(&root_path, "<root>");
            let mut error = self.event(
                generation,
                Event::Error {
                    error: ContractError {
                        code: ErrorCode::Internal,
                        message: format!(
                            "library scan failed for root {root_path} ({scope}): {detail}"
                        ),
                        retryable: true,
                    },
                },
            );
            error.job_id = Some(JobId("library-scan".into()));
            self.publish(error);
        }
        let _ = self.replace_library_with_metadata(generation, outcome.playlists, &complete_roots);
        // A favorite can change after the scan commits but before this event
        // is queued. Read and publish the current snapshot while holding the
        // library lock so the later event cannot restore an older favorite.
        let library = self.library.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = library.clone();
        let mut event = self.event(snapshot.generation, Event::LibrarySnapshot { snapshot });
        event.job_id = Some(JobId("library-scan".into()));
        self.publish(event);
    }
    pub fn replace_library(
        &self,
        generation: Generation,
        playlists: BTreeMap<String, Vec<PathBuf>>,
    ) -> LibrarySnapshot {
        self.replace_library_with_metadata(generation, playlists, &BTreeSet::new())
    }

    fn replace_library_with_metadata(
        &self,
        generation: Generation,
        playlists: BTreeMap<String, Vec<PathBuf>>,
        complete_roots: &BTreeSet<PathBuf>,
    ) -> LibrarySnapshot {
        // Build the ENTIRE id→path map in a local, then swap it in with ONE
        // lock write. Clearing the shared map first left a rebuild-sized
        // window where play commands for rows still on screen resolved
        // against an EMPTY map and failed with "track is not available
        // locally" — the flaky search-click rejection.
        let previous_ids_by_path: BTreeMap<PathBuf, TrackId> = self
            .track_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, path)| (path.clone(), id.clone()))
            .collect();
        // IDs belonging to the previous scan, or still referenced by the
        // live queue, must not be handed to a different file during this
        // rebuild. In particular, removing the file that owned the plain
        // metadata ID must not make a remaining duplicate steal it while a
        // queue or Discover session still refers to that old ID.
        let mut reserved_ids: std::collections::HashSet<String> = previous_ids_by_path
            .values()
            .map(|id| id.0.clone())
            .collect();
        {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            reserved_ids.extend(playback.queue().iter().map(|id| id.0.clone()));
            reserved_ids.extend(playback.history().iter().map(|id| id.0.clone()));
            reserved_ids.extend(playback.previews().iter().map(|id| id.0.clone()));
        }
        if let Some(current) = self
            .current_track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            reserved_ids.insert(current.0.clone());
        }
        let library_roots = self.scan_roots();
        let mut metadata_stores = BTreeMap::new();
        for root in &library_roots {
            match crate::library::metadata::TrackMetadataStore::load(root) {
                Ok(store) => {
                    metadata_stores.insert(root.clone(), Some((store.clone(), store)));
                }
                Err(error) => {
                    eprintln!("[luno-library] could not read portable metadata: {error}");
                    metadata_stores.insert(root.clone(), None);
                }
            }
        }
        let playlist_urls = library_roots.first()
            .and_then(|root| crate::library::mutations::PlaylistService::new(root).playlist_urls().ok())
            .unwrap_or_default();
        let mut rebuilt = BTreeMap::<TrackId, PathBuf>::new();
        let mut paths = BTreeMap::<PathBuf, TrackId>::new();
        let mut seen_ids = std::collections::HashSet::<String>::new();
        let mut tracks = Vec::new();
        let mut playlist_data = Vec::new();
        let mut scanned_by_root = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
        for (name, files) in playlists {
            let playlist_id = crate::contracts::types::PlaylistId(format!("playlist:{}", name));
            let mut ids = Vec::new();
            // Playlists are folders under the library root; the folder is
            // the destination directory for explicit save-to-playlist.
            let directory = if files.is_empty() {
                library_roots.iter().find_map(|root| {
                    let candidate = root.join(&name);
                    candidate.is_dir().then_some(candidate)
                })
            } else {
                files
                    .first()
                    .and_then(|first| first.parent().map(|p| p.to_path_buf()))
                    .filter(|dir| files.iter().all(|path| path.parent() == Some(dir.as_path())))
            };
            for path in files {
                if let Some(existing) = paths.get(&path) {
                    ids.push(existing.clone());
                    continue;
                }
                let metadata_root = library_roots
                    .iter()
                    .filter(|root| path.starts_with(root))
                    .max_by_key(|root| root.components().count())
                    .cloned();
                if let Some(root) = &metadata_root {
                    scanned_by_root.entry(root.clone()).or_default().push(path.clone());
                }
                let saved_record = metadata_root.as_ref().and_then(|root| {
                    metadata_stores.get(root)
                        .and_then(Option::as_ref)
                        .and_then(|(store, _)| store.get(root, &path))
                        .cloned()
                });
                let provider_metadata = self.provider_metadata.lock().unwrap_or_else(|e| e.into_inner()).get(&path).cloned();
                let metadata = provider_metadata
                    .clone()
                    .or_else(|| saved_record.as_ref().map(|record| record.song.clone()))
                    .unwrap_or_else(|| crate::domain::identity::filename_metadata(&path.to_string_lossy()));
                let album = saved_record.as_ref().and_then(|record| record.album.clone());
                let added_ms = saved_record.as_ref().and_then(|record| record.added_ms)
                    .or_else(|| crate::library::metadata::file_modified_ms(&path));
                if let Some(root) = &metadata_root {
                    if let Some(Some((store, _))) = metadata_stores.get_mut(root) {
                        let record = crate::library::metadata::TrackRecord {
                            added_ms,
                            song: metadata.clone(),
                            album: album.clone(),
                        };
                        if saved_record.as_ref() != Some(&record) {
                            if let Err(error) = store.set(root, &path, record) {
                                eprintln!("[luno-library] could not update portable track metadata: {error}");
                            }
                        }
                    }
                }
                let candidate = TrackId(crate::domain::identity::track_id(&metadata));
                // Keep an existing path's ID when it still has the same
                // metadata identity. Otherwise duplicate scan order could
                // reassign the plain ID to another copy (or promote a
                // surviving suffixed ID when its sibling disappears), leaving
                // active playback and Discover with keys absent from the new
                // library snapshot. New collisions remain path-discriminated.
                let prior_id = previous_ids_by_path
                    .get(&path)
                    .filter(|id| track_id_matches_path_candidate(id, &candidate, &path));
                let id = if let Some(prior_id) = prior_id {
                    prior_id.clone()
                } else if !seen_ids.contains(candidate.0.as_str())
                    && !reserved_ids.contains(candidate.0.as_str())
                {
                    candidate.clone()
                } else {
                    let discriminator = crate::domain::identity::path_discriminator(&path);
                    let base = format!("{}#{discriminator}", candidate.0);
                    let mut value = base.clone();
                    let mut collision = 2_u64;
                    while seen_ids.contains(value.as_str())
                        || reserved_ids.contains(value.as_str())
                    {
                        value = format!("{base}-{collision}");
                        collision = collision.saturating_add(1);
                    }
                    TrackId(value)
                };
                seen_ids.insert(id.0.clone());
                paths.insert(path.clone(), id.clone());
                rebuilt.insert(id.clone(), path.clone());
                let favorite = self.favorites.lock().unwrap_or_else(|e| e.into_inner()).contains(&path);
                tracks.push(Track {
                    id: id.clone(),
                    path: None,
                    title: metadata.title.clone(),
                    artist: (!metadata.artist.is_empty()).then_some(metadata.artist.clone()),
                    album,
                    duration_ms: (metadata.duration_ms != 0)
                        .then_some(metadata.duration_ms),
                    artwork_url: None,
                    favorite,
                    provider: metadata.provider.clone().map(|provider| {
                        crate::contracts::types::ProviderId {
                            provider: provider.provider,
                            id: provider.id,
                        }
                    }),
                    added_ms,
                });
                ids.push(id);
            }
            playlist_data.push(Playlist {
                id: playlist_id,
                name: name.clone(),
                path: directory.map(|dir| dir.display().to_string()),
                url: playlist_urls.get(&name).cloned(),
                ordered_track_ids: ids,
            });
        }
        let mut snapshot = LibrarySnapshot {
            version: CONTRACT_VERSION,
            generation,
            tracks,
            playlists: playlist_data,
        };
        for (root, stores) in &mut metadata_stores {
            let Some((store, original)) = stores else { continue };
            if complete_roots.contains(root) {
                store.retain_paths(root, scanned_by_root.get(root).into_iter().flatten());
            }
            if store != original {
                if let Err(error) = store.save(root) {
                    eprintln!("[luno-library] could not save portable track metadata: {error}");
                }
            }
        }
        // Reconcile favorite flags under the same lock used by favorite
        // toggles. A scan that began before a toggle must publish the latest
        // saved state, even if it read track metadata before the toggle.
        let mut favorites = self.favorites.lock().unwrap_or_else(|e| e.into_inner());
        for track in &mut snapshot.tracks {
            if let Some(path) = rebuilt.get(&track.id) {
                track.favorite = favorites.contains(path);
            }
        }
        let scanned = rebuilt.values().cloned().collect::<Vec<_>>();
        *self.library.lock().unwrap_or_else(|e| e.into_inner()) = snapshot.clone();
        // Single atomic swap — see the comment at the top of this function.
        *self.track_paths.lock().unwrap_or_else(|e| e.into_inner()) = rebuilt;
        favorites.project(scanned);
        snapshot
    }
    pub fn submit<T, F>(&self, spec: TaskSpec, work: F) -> Result<TaskHandle<T>, SpawnError>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> T + Send + 'static,
    {
        self.tasks.spawn(spec, work)
    }
    pub fn generation(&self, key: impl Into<String>, generation: Generation) -> TaskSpec {
        TaskSpec::new(key, generation, None)
    }
    pub fn session_task(
        &self,
        key: impl Into<String>,
        generation: Generation,
        session: SessionId,
    ) -> TaskSpec {
        TaskSpec::new(key, generation, Some(session))
    }
    pub fn publish_allowed(&self, spec: &TaskSpec) -> bool {
        self.tasks.is_current(spec)
    }
    pub fn shutdown(&self, deadline: Duration) -> ShutdownReport {
        self.tasks.shutdown(deadline)
    }
    pub fn is_closing(&self) -> bool {
        self.tasks.is_closing()
    }

    pub fn dispatch(&self, envelope: CommandEnvelope) -> Result<Value, ContractError> {
        if envelope.request_id.trim().is_empty() {
            return Err(ContractError::invalid("request_id must not be empty"));
        }
        // Provider lookup and serial library mutations may take seconds. These
        // independent controls use a lifecycle read guard instead of queuing
        // behind that work; shutdown takes its writer before closing output.
        // Transport and queue controls own their playback/queue locks and must
        // never wait for slow background work. A ListenBrainz Discover call used to
        // hold the serial admission for a few seconds while the recommendation
        // fetch ran, so every Next clicked in that window queued behind the
        // network request (measured ~1 s per click in the real UI). Discover
        // itself is a read-only provider call serialized by its own service
        // lock, so it takes the lifecycle read guard too.
        let responsive = matches!(&envelope.command,
            Command::Pause | Command::Resume | Command::SetVolume { .. } | Command::CancelJob { .. }
                | Command::Play { .. } | Command::PlayWithContext { .. }
                | Command::PlayFromPlaylist { .. } | Command::Next | Command::Previous
                | Command::PlayNext { .. } | Command::AddToQueue { .. }
                | Command::RemoveFromQueue { .. } | Command::ReorderQueue { .. }
                | Command::ClearQueue | Command::ToggleShuffle | Command::SetRepeat { .. }
                | Command::Seek { .. } | Command::Discover { .. });
        let _responsive_admission = responsive.then(|| self.responsive_admission.read().unwrap_or_else(|e| e.into_inner()));
        let admission = (!responsive).then(|| self.admission.lock().unwrap_or_else(|e| e.into_inner()));
        if !matches!(&envelope.command, Command::Shutdown { .. }) && self.is_closing() {
            return Err(ContractError {
                code: ErrorCode::ShuttingDown,
                message: "backend is shutting down".into(),
                retryable: false,
            });
        }
        match envelope.command {
            Command::GetLibrary => {
                let snapshot = self.library();
                self.publish(self.event(
                    snapshot.generation,
                    Event::LibrarySnapshot {
                        snapshot: snapshot.clone(),
                    },
                ));
                serde_json::to_value(snapshot).map_err(|e| ContractError {
                    code: ErrorCode::Internal,
                    message: e.to_string(),
                    retryable: false,
                })
            }
            Command::ScanLibrary => {
                let generation = self.scan_async().map_err(|e| match e {
                    SpawnError::AtCapacity => ContractError {
                        code: ErrorCode::Busy,
                        message: "task capacity is full".into(),
                        retryable: true,
                    },
                    SpawnError::ShuttingDown => ContractError {
                        code: ErrorCode::ShuttingDown,
                        message: "backend is shutting down".into(),
                        retryable: false,
                    },
                    SpawnError::ThreadSpawnFailed => ContractError {
                        code: ErrorCode::Internal,
                        message: "background task could not start".into(),
                        retryable: true,
                    },
                })?;
                Ok(serde_json::json!({ "generation": generation.0, "job_id": "library-scan" }))
            }
            Command::LoadConfig { home } => self.load_config(PathBuf::from(home)),
            Command::RegisterRoot { root } => {
                let root = PathBuf::from(root);
                if !root.is_absolute() || root.to_string_lossy().chars().any(char::is_control) {
                    return Err(ContractError::invalid("library root must be an absolute directory"));
                }
                self.set_scan_roots(vec![root.clone()]);
                Ok(serde_json::json!({ "root": root.display().to_string() }))
            }
            Command::PromoteAudioOutput { temporary, destination } => {
                self.promote_audio_output(
                    PathBuf::from(temporary),
                    PathBuf::from(destination),
                )
            }
            Command::SyncMarkers { folder } => {
                let folder = validate_library_path(self, &PathBuf::from(&folder), false)?;
                let markers = Markers::load_checked(folder).map_err(|message| ContractError {
                    code: if message.contains("missing") {
                        ErrorCode::NotFound
                    } else {
                        ErrorCode::InvalidRequest
                    },
                    message,
                    retryable: false,
                })?;
                Ok(serde_json::json!({
                    "successful": markers.successful.len(),
                    "permanent_failures": markers.failed.len()
                }))
            }
            Command::PreviewDownloadPlaylist { url, destination } => self.preview_download_playlist(&url, PathBuf::from(destination)),
            Command::SearchDownloader { query, try_soundcloud, limit } => {
                let query = query.trim().to_owned();
                let sources = crate::download::workflows::search_sources(&query, try_soundcloud)
                    .map_err(|error| ContractError::invalid(format!("invalid downloader search: {error:?}")))?;
                let limit = limit.clamp(1, crate::contracts::types::MAX_DOWNLOADER_SEARCH_LIMIT);
                let helper = self.bundle_helper.lock().unwrap_or_else(|e| e.into_inner()).clone();
                // Without the bundled download helper there is nothing to
                // search with: report Unavailable so the UI surfaces the exact
                // reason instead of silently showing "no matches".
                let Some(helper) = helper else {
                    return Err(ContractError {
                        code: ErrorCode::Unavailable,
                        message: "downloader search is unavailable until the bundled download helper is configured".into(),
                        retryable: false,
                    });
                };
                // Search shells out to the bundled yt-dlp binary directly (the
                // helper script is a download wrapper, not a search tool). The
                // binary lives beside the helper in the managed resources dir.
                let managed_dir = helper.parent().map(PathBuf::from);
                let ytdlp = crate::process::executables::discover(
                    crate::process::executables::ExecutableKind::YtDlp,
                    managed_dir.as_deref(),
                );
                let ytdlp = match ytdlp {
                    Ok(path) => path,
                    Err(error) => {
                        return Err(ContractError {
                            code: ErrorCode::Unavailable,
                            message: format!("downloader search is unavailable: {error}"),
                            retryable: false,
                        });
                    }
                };
                if query.starts_with("http://") || query.starts_with("https://") {
                    let found = crate::download::search::resolve_download_url(&self.supervisor, &ytdlp, &query)
                        .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
                    return Ok(serde_json::to_value(found).unwrap_or(Value::Null));
                }
                // The bundled yt-dlp is a large self-extracting executable and
                // can spend most of the old 30-second window merely starting.
                // YouTube's public results page gives us the same metadata in
                // one request; retain yt-dlp below as a compatibility fallback.
                if limit <= 25 && helper.file_name().and_then(|name| name.to_str()) == Some("luno-download-helper") {
                    match crate::download::search::search_youtube_web(&query, limit) {
                        Ok(found) if !found.is_empty() => return Ok(serde_json::to_value(found).unwrap_or(Value::Null)),
                        Ok(_) => eprintln!("[luno-downloader] fast YouTube search returned no parsable results; trying yt-dlp"),
                        Err(error) => eprintln!("[luno-downloader] fast YouTube search unavailable: {error}; trying yt-dlp"),
                    }
                }
                // Run provider searches in parallel so combined latency is the
                // max of the two rather than the sum.
                let mut results = Vec::new();
                let mut failures = Vec::new();
                let provider_count = sources.len();
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for (provider, source_query) in sources {
                        let provider_name = format!("{provider:?}").to_lowercase();
                        let user_query = source_query
                            .split_once(':')
                            .map(|(_, rest)| rest.to_string())
                            .unwrap_or_else(|| source_query.clone());
                        let ytdlp = ytdlp.clone();
                        let limit = limit;
                        handles.push(scope.spawn(move || {
                            crate::download::search::search_provider(&ytdlp, &provider_name, &user_query, limit)
                        }));
                    }
                    for handle in handles {
                        match handle.join() {
                            Ok(Ok(found)) => results.extend(found),
                            Ok(Err(error)) => failures.push(error),
                            Err(_) => failures.push("downloader search worker stopped unexpectedly".into()),
                        }
                    }
                });
                if results.is_empty() && failures.len() == provider_count {
                    return Err(ContractError {
                        code: ErrorCode::Unavailable,
                        message: format!("music search failed: {}", failures.join("; ")),
                        retryable: true,
                    });
                }
                Ok(serde_json::to_value(results).unwrap_or(Value::Null))
            }
            Command::Discover { artist, title, limit } => {
                let limit = limit.clamp(1, crate::contracts::types::MAX_DISCOVER_LIMIT);
                let mut discovery = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
                match discovery.get_similar(&artist, &title, limit, &self.library_recommendations()) {
                    DiscoveryResult::Success(items) => serde_json::to_value(items).map_err(|error| {
                        ContractError::invalid(format!("discovery serialization: {error}"))
                    }),
                    DiscoveryResult::Error(DiscoveryError::Request(message)) => {
                        eprintln!("[luno-discovery] {message}");
                        Err(ContractError {
                            code: ErrorCode::Unavailable,
                            message: "Could not load recommendations. Try again later.".into(),
                            retryable: true,
                        })
                    }
                }
            }
            Command::PreviewTap { key, seeds } => self.preview_tap(&seeds, &key),
            Command::PreviewPrefetch { seeds } => self.preview_prefetch(&seeds),
            Command::PreviewNext => self.preview_step(true),
            Command::PreviewPrevious => self.preview_step(false),
            Command::PreviewCancel => self.preview_cancel(),
            Command::DiscoverEnable { seeds } => self.discover_enable(&seeds),
            Command::DiscoverDisable => self.discover_disable(),
            Command::DiscoverAdvance => self.discover_advance(),
            Command::DiscoverSelect { key } => self.discover_select(&key),
            Command::Save { key, playlist_id } => self.save_preview(&key, &playlist_id),
            Command::ValidateDirectUrl { url, destination } => {
                crate::download::workflows::validate_http_url(&url)
                    .map_err(|_| ContractError::invalid("URL must use http or https"))?;
                let destination = PathBuf::from(destination);
                if !destination.is_absolute() {
                    return Err(ContractError::invalid("destination must be an absolute path"));
                }
                validate_library_path(self, &destination, true)?;
                // Best-effort metadata resolution so direct-URL/queue downloads
                // can be named "Artist - Title" instead of the opaque job id.
                // A probe failure degrades the filename, never the download.
                let mut title = None;
                let mut artist = None;
                let mut thumbnail_url = None;
                let mut duration_secs = None;
                match self.discover_ytdlp() {
                    Ok(ytdlp) => match crate::download::search::probe_media(&ytdlp, url.trim()) {
                        Ok(probe) => {
                            title = (!probe.title.is_empty()).then_some(probe.title);
                            artist = probe.artist;
                            thumbnail_url = probe.thumbnail_url;
                            duration_secs = probe.duration;
                        }
                        Err(error) => eprintln!("[luno-downloader] URL metadata probe failed: {error}"),
                    },
                    Err(error) => eprintln!("[luno-downloader] URL metadata probe unavailable: {error}"),
                }
                Ok(serde_json::json!({
                    "url": url.trim(),
                    "destination": destination.display().to_string(),
                    "title": title,
                    "artist": artist,
                    "thumbnail_url": thumbnail_url,
                    "duration_secs": duration_secs,
                }))
            }
            Command::PreviewCsv { csv } => {
                let tracks = crate::download::csv::parse(csv.as_bytes())
                    .map_err(|error| ContractError::invalid(format!("invalid CSV: {error:?}")))?;
                Ok(serde_json::json!({ "rows": tracks.iter().enumerate().map(|(index, track)| serde_json::json!({
                    "id": format!("csv:{}", index + 1), "title": track.title, "artist": track.artist,
                    "album": track.album, "url": track.url
                })).collect::<Vec<_>>() }))
            }
            Command::QueueUrls { urls } => {
                let mut accepted = Vec::new();
                let mut rejected = Vec::new();
                for url in urls {
                    match crate::download::workflows::validate_http_url(&url) {
                        Ok(url) => accepted.push(url.to_owned()),
                        Err(_) => rejected.push(serde_json::json!({ "url": url.trim(), "reason": "invalid HTTP/HTTPS URL" })),
                    }
                }
                Ok(serde_json::json!({ "accepted": accepted, "rejected": rejected }))
            }
            Command::SelectLibraryRoot { root } => {
                let root = PathBuf::from(root);
                if !root.is_absolute() || root.to_string_lossy().chars().any(char::is_control) { return Err(ContractError::invalid("library root must be an absolute directory")); }
                if !root.is_dir() { return Err(ContractError { code: ErrorCode::NotFound, message: "library root does not exist".into(), retryable: false }); }
                let root = std::fs::canonicalize(root).map_err(|_| ContractError::invalid("library root could not be canonicalized"))?;
                self.set_scan_roots(vec![root.clone()]);
                Ok(serde_json::json!({ "root": root.display().to_string() }))
            }
            Command::CreatePlaylist { name } => self.create_playlist(&name),
            Command::SetPlaylistUrl { playlist_id, url } => self.set_playlist_url(&playlist_id, url.as_deref()),
            Command::SetPlaylistUrls { playlist_id, urls } => self.set_playlist_urls(&playlist_id, &urls),
            Command::SyncPlaylist { playlist_id } => self.sync_playlist(&playlist_id),
            Command::PlaylistSyncSources { playlist_id } => self.playlist_sync_sources(&playlist_id),
            Command::PlaylistSyncLog { playlist_id } => self.playlist_sync_log(&playlist_id),
            Command::PlaylistSyncReviewSummary => self.playlist_sync_review_summary(),
            Command::PlaylistSyncIssues { playlist_id } => self.playlist_sync_issues(&playlist_id),
            Command::PlaylistSyncCandidates { playlist_id, video_id } => self.playlist_sync_candidates(&playlist_id, &video_id),
            Command::PlaylistSyncSelectSource { playlist_id, video_id, source_video_id } => self.playlist_sync_select_source(&playlist_id, &video_id, &source_video_id),
            Command::PlaylistSyncResolveIssue { playlist_id, video_id, replacement_track_id } => self.playlist_sync_resolve_issue(&playlist_id, &video_id, replacement_track_id.as_ref()),
            Command::DeletePlaylist { playlist_id, final_copy_review_id } => self.delete_playlist(&playlist_id, final_copy_review_id.as_deref()),
            Command::AddTracksToPlaylist { track_ids, playlist_id } => self.add_tracks_to_playlist(&track_ids, &playlist_id),
            Command::DeleteTracks { track_ids, final_copy_review_id } => self.delete_tracks(&track_ids, final_copy_review_id.as_deref()),
            Command::EditTrackMetadata { track_id, artist, title } => self.edit_track_metadata(track_id, &artist, &title),
            Command::StartDownload { job_id, destination, helper, source } => self.start_download(job_id, PathBuf::from(destination), PathBuf::from(helper), source),
            Command::RetryDownload { job_id } => {
                let (destination, helper, source) = self.download_requests.lock().unwrap_or_else(|e| e.into_inner()).get(&job_id.0).cloned().ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "download request not found".into(), retryable: false })?;
                self.start_download(job_id, destination, helper, source)
            }
            Command::BundleHelperPath => match self.bundle_helper.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(helper) => Ok(serde_json::json!({ "helper": helper.display().to_string() })),
                None => Err(ContractError { code: ErrorCode::Unavailable, message: "bundled download helper is unavailable".into(), retryable: false }),
            },
            Command::LoadSettings { home } => self.load_config(PathBuf::from(home)),
            Command::ResolveRuntimeHome => {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .ok_or_else(|| ContractError::invalid("runtime home is unavailable"))?;
                validate_home(&home)?;
                Ok(serde_json::json!({ "home": home.display().to_string() }))
            }
            Command::SaveSettings { home, settings } => self.save_settings(PathBuf::from(home), settings),
            Command::TransferPreview { manifest, destination } => self.transfer_preview(&manifest, PathBuf::from(destination)),
            Command::TransferExport => self.transfer_export(),
            Command::TransferApply { manifest, destination, approvals } => self.transfer_apply(&manifest, PathBuf::from(destination), approvals),
            Command::ToggleFavorite { track_id } => self.toggle_favorite(track_id),
            Command::RecordRecent { track_id } => {
                if !self.track_paths.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&track_id) {
                    return Err(ContractError {
                        code: ErrorCode::NotFound,
                        message: "track is not available locally".into(),
                        retryable: false,
                    });
                }
                self.record_recent(track_id);
                Ok(Value::Null)
            }
            Command::GetRecent => serde_json::to_value(self.recent.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .map_err(|_| ContractError {
                    code: ErrorCode::Internal,
                    message: "recent history unavailable".into(),
                    retryable: false,
                }),
            Command::ClearRecent => {
                self.recent.lock().unwrap_or_else(|e| e.into_inner()).clear();
                Ok(Value::Null)
            }
            Command::ImportLegacyPlayCounts { track_plays } => self.import_legacy_play_counts(&track_plays),
            Command::PlayNext { track_ids } => self.queue_insert(track_ids, true),
            Command::AddToQueue { track_ids } => self.queue_insert(track_ids, false),
            Command::RemoveFromQueue { index } => self.queue_remove(index),
            Command::ReorderQueue { from, to } => self.queue_reorder(from, to),
            Command::ClearQueue => {
                #[cfg(target_os = "macos")]
                let mut owner = self.playback_owner_lock();
                #[cfg(target_os = "macos")]
                {
                    Self::advance_playback_owner(&mut owner);
                    self.tasks.cancel_key("playback-heartbeat");
                    self.tasks.cancel_key("playback-load");
                    self.tasks.cancel_key("preview-heartbeat");
                }
                self.end_discover(false);
                self.invalidate_preview_without_restore();
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).clear();
                #[cfg(target_os = "macos")]
                {
                    if let Ok(mut backend) = self.audio.lock() { backend.stop(); }
                    if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.stop(); }
                    *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Stopped;
                    *self.current_track.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                self.request_play_statistics_flush();
                self.publish_queue_snapshot();
                Ok(Value::Null)
            }
            Command::ToggleShuffle => {
                let disabling_shuffle_during_discover = self.discover.lock().unwrap_or_else(|e| e.into_inner())
                    .as_ref().is_some_and(|mode| mode.is_active())
                    && self.playback.lock().unwrap_or_else(|e| e.into_inner()).shuffle();
                if !disabling_shuffle_during_discover {
                    self.end_discover(true);
                }
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).toggle_shuffle();
                if disabling_shuffle_during_discover {
                    let physical = self.playback.lock().unwrap_or_else(|e| e.into_inner()).queue().to_vec();
                    if let Some(mode) = self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        mode.update_physical_order(physical);
                    }
                    self.discover_sync_queue();
                }
                self.sync_preview_physical_queue();
                self.publish_queue_snapshot();
                Ok(Value::Null)
            }
            Command::SetRepeat { repeat } => {
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).set_repeat(match repeat {
                    ContractRepeatMode::Off => crate::playback::queue::RepeatMode::Off,
                    ContractRepeatMode::One => crate::playback::queue::RepeatMode::One,
                    ContractRepeatMode::All => crate::playback::queue::RepeatMode::All,
                });
                self.publish_queue_snapshot();
                Ok(Value::Null)
            }
            Command::CancelJob { job_id } => {
                if self.downloads.cancel_job(&job_id.0) {
                    Ok(Value::Null)
                } else if self.tasks.cancel_key(&job_id.0) {
                    Ok(Value::Null)
                } else {
                    Err(ContractError {
                        code: ErrorCode::NotFound,
                        message: "job not found".into(),
                        retryable: false,
                    })
                }
            }
            #[cfg(not(target_os = "macos"))]
            Command::Play { .. } | Command::PlayWithContext { .. } | Command::PlayFromPlaylist { .. } | Command::Resume | Command::Next | Command::Previous | Command::Pause | Command::Seek { .. } | Command::SetVolume { .. } => Err(ContractError {
                code: ErrorCode::Unavailable,
                message: "audio backend unavailable on this platform".into(),
                retryable: false,
            }),
            #[cfg(target_os = "macos")]
            Command::Play { track_id } => {
                let started = std::time::Instant::now();
                let result = self.play_track(track_id);
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command play: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::PlayWithContext { track_id, context } => {
                let started = std::time::Instant::now();
                let result = self.play_with_context(track_id, context);
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command play_with_context: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::PlayFromPlaylist { track_id, context, playlist_id } => {
                let started = std::time::Instant::now();
                let result = self.play_from_playlist(track_id, context, playlist_id);
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command play_from_playlist: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::Next => {
                let started = std::time::Instant::now();
                let result = self.next_track();
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command next: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::Previous => {
                let started = std::time::Instant::now();
                let result = self.previous_track();
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command previous: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::Pause => {
                let started = std::time::Instant::now();
                let result = self.pause_track();
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command pause: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::Resume => {
                let started = std::time::Instant::now();
                let result = self.resume_track();
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command resume: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::Seek { position_ms } => {
                let started = std::time::Instant::now();
                let result = self.seek_track(position_ms);
                if started.elapsed() > std::time::Duration::from_millis(150) {
                    crate::diagnostics::record(&format!("slow transport command seek: {:?}", started.elapsed()));
                }
                result
            }
            #[cfg(target_os = "macos")]
            Command::SetVolume { volume } => self.set_volume(volume),
            Command::VideoSource { track_id } => self.video_stage_track(track_id),
            Command::VideoStage { track_id } => self.video_stage_track(track_id),
            Command::SetVideoMode { enabled } => self.set_video_mode(enabled),
            Command::VideoPlay => self.video_mutate(|video| video.status = crate::contracts::events::VideoStatus::Playing),
            Command::VideoPause => self.video_mutate(|video| video.status = crate::contracts::events::VideoStatus::Paused),
            Command::VideoSeek { position_ms } => self.video_mutate(|video| video.position_ms = position_ms as u64),
            Command::VideoResize { .. } => Ok(Value::Null),
            Command::SetVideoSurface { visible } => {
                self.video_surface_active.store(visible, Ordering::Release);
                if visible {
                    // Opening the song page is the one moment background video
                    // work is useful: stage the audible item and its successors.
                    self.kick_video_pipeline();
                } else {
                    // Leaving the page stops speculative downloads immediately
                    // AND cancels the download currently in flight (the loop
                    // flag alone left a yt-dlp/ffmpeg job running for the rest
                    // of the track, competing with playback and transport).
                    self.video_prefetch_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
                    self.video_cancel.lock().unwrap_or_else(|e| e.into_inner()).store(true, Ordering::Release);
                    *self.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner()) = false;
                }
                Ok(Value::Null)
            }
            Command::VideoFullscreen { fullscreen } => self.video_mutate(|video| video.fullscreen = fullscreen),
            Command::Shutdown { reason } => {
                let report =
                    self.shutdown_events_locked(reason, Duration::from_millis(500), admission.as_ref().expect("shutdown owns serial admission"));
                if report.failed {
                    Err(ContractError {
                        code: ErrorCode::Internal,
                        message: "shutdown failed because a worker panicked".into(),
                        retryable: false,
                    })
                } else if report.timed_out {
                    Err(ContractError {
                        code: ErrorCode::Internal,
                        message: "shutdown timed out; tasks or events remain undelivered".into(),
                        retryable: false,
                    })
                } else {
                    Ok(Value::Null)
                }
            }
        }
    }

    fn load_config(&self, home: PathBuf) -> Result<Value, ContractError> {
        validate_home(&home)?;
        // Remember where settings live so backend-originated changes
        // (video-mode toggle) can persist immediately.
        *self.settings_home.lock().unwrap_or_else(|e| e.into_inner()) = Some(home.clone());
        *self.play_statistics.lock().unwrap_or_else(|e| e.into_inner()) = crate::playback::statistics::PlayStatistics::load(&home);
        let path = home.join(".luno_config.json");
        let config = match crate::persistence::legacy::read_config(&path) {
            Ok(config) => config,
            Err(error) if error.contains("No such file") || error.contains("not found") => {
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "configuration is missing".into(),
                    retryable: false,
                });
            }
            Err(_) => {
                return Err(ContractError {
                    code: ErrorCode::InvalidRequest,
                    message: "configuration is corrupt".into(),
                    retryable: false,
                });
            }
        };
        let root = config.music_root.map(|value| value.trim().to_owned());
        if root.as_deref().is_some_and(str::is_empty) {
            return Err(ContractError {
                code: ErrorCode::InvalidRequest,
                message: "configuration music root is empty".into(),
                retryable: false,
            });
        }
        let root = root.map(|root| {
            let root = PathBuf::from(root);
            if root.is_absolute() { root } else { home.join(&root) }
        });
        if let Some(root) = &root {
            if !root.is_absolute() || root.to_string_lossy().chars().any(char::is_control) || !root.is_dir() {
                return Err(ContractError::invalid("configuration music root is unsafe or unavailable"));
            }
        }
        let youtube_cookies_browser = config.youtube_cookies_browser
            .filter(|browser| crate::download::search::is_supported_ytdlp_cookie_browser(browser));
        *self.youtube_cookies_browser.lock().unwrap_or_else(|e| e.into_inner()) = youtube_cookies_browser.clone();
        self.set_scan_roots(root.clone().into_iter().collect());
        // Apply the persisted master volume to engine state so the first track
        // after startup plays at the saved level before the user touches the
        // slider. The backend itself is a no-op until a track is loaded; the
        // stored value is what `start_selected_track` reapplies on load.
        if let Some(volume) = config.volume {
            let volume = volume.clamp(0.0, 1.0) as f32;
            self.volume.store(volume.to_bits(), Ordering::Release);
        }
        if let Some(paths) = config.favorite_songs {
            let mut favorites = self.favorites.lock().unwrap_or_else(|e| e.into_inner());
            for path in paths {
                favorites.set(path, true);
            }
        }
        // Song-page video mode: seed the runtime flag so auto-staging and
        // queue prefetch resume exactly where the last session left them.
        let video_mode = config.video_mode.unwrap_or(false);
        *self.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = video_mode;
        // Media keys: default ON — Luno must own the hardware keys unless the
        // user explicitly opted out (Settings ▸ Playback).
        self.media_keys_enabled.store(config.global_keys.unwrap_or(true), Ordering::Release);
        #[cfg(target_os = "macos")]
        if self.media_keys_enabled.load(Ordering::Acquire) {
            crate::media_keys::MediaKeys::claim_now_playing();
        } else {
            crate::media_keys::clear_now_playing();
        }
        self.publish_play_statistics_snapshot();
        Ok(serde_json::json!({
            "music_root": root.map(|path| path.display().to_string()),
            "auto_discovery": config.auto_discovery,
            "volume": config.volume,
            "sleep_timer": config.sleep_timer,
            "global_keys": config.global_keys,
            "video_mode": video_mode,
            "youtube_cookies_browser": youtube_cookies_browser.as_deref().unwrap_or("none"),
            "favorite_songs": self.favorites.lock().unwrap_or_else(|e| e.into_inner()).paths().map(str::to_owned).collect::<Vec<_>>(),
        }))
    }

    fn save_settings(&self, home: PathBuf, settings: crate::contracts::types::SettingsInput) -> Result<Value, ContractError> {
        validate_home(&home)?;
        let youtube_cookies_browser = settings.youtube_cookies_browser.clone();
        if home.as_os_str().is_empty()
            || settings.favorite_songs.iter().any(|path| path.is_empty() || path.contains('\0') || path.chars().any(char::is_control))
            || settings.volume.is_some_and(|volume| !volume.is_finite() || !(0.0..=1.0).contains(&volume))
        {
            return Err(ContractError::invalid("settings contain an unsafe path"));
        }
        if let Some(root) = settings.music_root.as_deref() {
            let root = PathBuf::from(root);
            if !root.is_absolute() || !root.is_dir() {
                return Err(ContractError::invalid("music root must be an existing absolute directory"));
            }
        }
        if youtube_cookies_browser.as_deref().is_some_and(|browser| browser != "none" && !crate::download::search::is_supported_ytdlp_cookie_browser(browser)) {
            return Err(ContractError::invalid("unsupported browser for YouTube playlist sign-in"));
        }
        // MERGE semantics: overlay only the fields this caller actually knows
        // about onto the existing file. Whole-file replacement here let any
        // partial writer (video-mode toggle, settings panel) silently wipe
        // unrelated preferences — and let a second app instance clobber
        // video_mode back to false while a download was in flight.
        let mut merged: serde_json::Value = std::fs::read(&home.join(".luno_config.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        if !merged.is_object() {
            merged = serde_json::json!({});
        }
        let favorite_songs = self.favorites.lock().unwrap_or_else(|e| e.into_inner())
            .paths().map(str::to_owned).collect::<Vec<_>>();
        let incoming = serde_json::json!({
            "music_root": settings.music_root,
            "auto_discovery": settings.auto_discovery,
            "volume": settings.volume,
            "sleep_timer": settings.sleep_timer,
            "global_keys": settings.global_keys,
            "video_mode": settings.video_mode,
            // Favorite toggles are persisted by the backend as they happen.
            // The settings view can hold an older snapshot, so never let a
            // general preferences save replace this authoritative set.
            "favorite_songs": favorite_songs,
        });
        if let (Some(target), Some(source)) = (merged.as_object_mut(), incoming.as_object()) {
            for (key, value) in source {
                if !value.is_null() {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
        if let Some(browser) = youtube_cookies_browser.as_deref() {
            if let Some(target) = merged.as_object_mut() {
                if browser == "none" {
                    target.remove("youtube_cookies_browser");
                } else {
                    target.insert("youtube_cookies_browser".into(), Value::String(browser.to_owned()));
                }
            }
        }
        let bytes = serde_json::to_vec_pretty(&merged).map_err(|_| ContractError { code: ErrorCode::Internal, message: "settings could not be encoded".into(), retryable: false })?;
        let path = home.join(".luno_config.json");
        crate::persistence::atomic_write::write_atomic(&path, &bytes).map_err(|_| ContractError { code: ErrorCode::Internal, message: "settings could not be persisted".into(), retryable: true })?;
        if let Some(browser) = youtube_cookies_browser {
            *self.youtube_cookies_browser.lock().unwrap_or_else(|e| e.into_inner()) = (browser != "none").then_some(browser);
        }
        // Live-apply the media-keys toggle so hardware keys follow immediately.
        if let Some(enabled) = settings.global_keys {
            self.media_keys_enabled.store(enabled, Ordering::Release);
            #[cfg(target_os = "macos")]
            if enabled {
                crate::media_keys::MediaKeys::claim_now_playing();
            } else {
                crate::media_keys::clear_now_playing();
                *self.now_playing_track.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        Ok(serde_json::json!({ "saved": true }))
    }

    fn preview_download_playlist(&self, url: &str, destination: PathBuf) -> Result<Value, ContractError> {
        let url = crate::download::sync::playlist_url(url).ok_or_else(|| ContractError::invalid("enter a valid YouTube playlist URL"))?;
        let root = self.playlist_mutation_root()?;
        let destination = std::fs::canonicalize(destination).map_err(|_| ContractError::invalid("playlist destination is unavailable"))?;
        if !destination.is_dir() || !destination.starts_with(&root) || destination == root {
            return Err(ContractError::invalid("choose a physical playlist folder inside the music library"));
        }
        let ytdlp = self.discover_ytdlp().map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: false })?;
        let browser = self.youtube_cookies_browser.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut listing = crate::download::search::playlist_listing_with_browser_fallback(&self.supervisor, &ytdlp, &url, browser.as_deref(), &CancellationToken::new())
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let sync_state = crate::download::sync::PlaylistSyncState::load(&destination).map_err(ContractError::invalid)?;
        let review = crate::download::sync::PlaylistSyncReviewState::load(&destination).map_err(ContractError::invalid)?;
        for entry in &listing.unavailable_entries {
            if entry.id.as_ref().is_some_and(|id| sync_state.sources.get(id).is_some_and(|source| source.retry_pending)) {
                listing.entries.push(crate::download::sync::restore_entry_metadata(entry, &sync_state));
                listing.unavailable -= 1;
            }
        }
        let plan = crate::download::sync::preview_plan(&root, &destination, &listing.entries, &sync_state, &review);
        let items = plan.items.into_iter().map(|item| {
            let (artist, title) = crate::download::sync::parse_title(&item.entry.title);
            let source = item.source_override.map(|source| source.url).or(item.entry.url).unwrap_or_default();
            crate::contracts::types::SearchResult { provider: "youtube".into(), query: source.clone(), title,
                artist: (!artist.is_empty()).then_some(artist), duration: item.entry.duration_secs.map(|seconds| format!("{}:{:02}", seconds / 60, seconds % 60)), thumbnail_url: None, url: Some(source) }
        }).collect();
        serde_json::to_value(crate::contracts::types::PlaylistDownloadPreview { url, title: listing.title, total: listing.total,
            downloaded: plan.downloaded, unavailable: listing.unavailable + plan.unavailable, skipped: plan.skipped, items })
            .map_err(|_| ContractError::invalid("playlist preview could not be encoded"))
    }

    fn start_download(&self, job_id: JobId, destination: PathBuf, helper: PathBuf, source: String) -> Result<Value, ContractError> {
        let _media_admission = self.media_download_admission.lock().unwrap_or_else(|e| e.into_inner());
        if self.playlist_sync_active.load(Ordering::Acquire) {
            return Err(ContractError { code: ErrorCode::Busy, message: "playlist sync is already running".into(), retryable: true });
        }
        let root = self.scan_roots().first().cloned().ok_or_else(|| ContractError::invalid("no configured library root"))?;
        let root = std::fs::canonicalize(root).map_err(|_| ContractError { code: ErrorCode::NotFound, message: "configured library root is unavailable".into(), retryable: false })?;
        let parent = destination.parent().ok_or_else(|| ContractError::invalid("destination must name a file"))?;
        let parent = if parent.exists() {
            std::fs::canonicalize(parent).map_err(|_| ContractError::invalid("destination directory is unavailable"))?
        } else {
            let ancestor = parent
                .ancestors()
                .find(|candidate| candidate.exists())
                .unwrap_or(std::path::Path::new("/"));
            let ancestor = std::fs::canonicalize(ancestor).map_err(|_| ContractError::invalid("destination directory is unavailable"))?;
            if !ancestor.starts_with(&root) {
                return Err(ContractError::invalid("download helper or destination is unsafe"));
            }
            std::fs::create_dir_all(parent).map_err(|_| ContractError::invalid("destination directory is unavailable"))?;
            std::fs::canonicalize(parent).map_err(|_| ContractError::invalid("destination directory is unavailable"))?
        };
        if !parent.starts_with(&root) || !helper.is_absolute() || !helper.is_file() {
            return Err(ContractError::invalid("download helper or destination is unsafe"));
        }
        let source = source.replace('\r', " ").replace('\n', " ").trim().to_owned();
        let generation = self.next_generation();
        let job = job_id.clone();
        let coordinator = self.downloads.clone();
        let state = self.clone();
        let helper_for_worker = helper.clone();
        let source_for_worker = source.clone();
        let worker_home = download_worker_home(&root, &job.0, generation.0);
        if std::fs::create_dir_all(&worker_home).is_err() {
            let _ = std::fs::remove_dir_all(&worker_home);
            return Err(ContractError::invalid("download worker home is unavailable"));
        }
        let worker_home_cleanup = worker_home.clone();
        let request_destination = destination.clone();
        let receiver = coordinator.events_for(&job.0);
        let start_result = coordinator.start(crate::download::coordinator::DownloadRequest { job_id: job.0.clone(), destination }, Box::new(move |temporary, token, progress| {
            let result = if token.is_cancelled() {
                Err("cancelled".into())
            } else {
                crate::download::workflows::run_download_helper(&helper_for_worker, temporary, &source_for_worker, &worker_home, token, progress)
            };
            let _ = std::fs::remove_dir_all(&worker_home);
            result
        }));
        if let Err(error) = start_result {
            coordinator.remove_events_for(&job.0);
            let _ = std::fs::remove_dir_all(&worker_home_cleanup);
            let (code, message, retryable) = match error {
                crate::download::coordinator::StartError::Busy => (ErrorCode::Busy, "The download queue is busy or this job is already running. Wait for an active download to finish.", true),
                crate::download::coordinator::StartError::ShuttingDown => (ErrorCode::ShuttingDown, "Luno is shutting down. Reopen the app before downloading.", false),
                crate::download::coordinator::StartError::InvalidRequest => (ErrorCode::InvalidRequest, "Could not prepare the download. Check that the destination is available and writable.", false),
            };
            return Err(ContractError { code, message: message.into(), retryable });
        }
        self.download_requests.lock().unwrap_or_else(|e| e.into_inner()).insert(job.0.clone(), (request_destination, helper.clone(), source.clone()));
        let spec = self.generation(format!("download-{}", job.0), generation);
        let worker_job = job.clone();
        if self.submit(spec, move |task_token| {
            while !state.is_closing() {
                if task_token.is_cancelled() { break; }
                let Ok(event) = receiver.recv_timeout(Duration::from_millis(50)) else {
                    continue;
                };
                use crate::download::coordinator::DownloadEvent;
                let (state_value, progress, error, phase) = match &event {
                    DownloadEvent::Started { .. } => (crate::contracts::types::JobState::Running, None, None, None),
                    DownloadEvent::Progress { fraction, .. } => (crate::contracts::types::JobState::Running, Some(*fraction), None, None),
                    DownloadEvent::Finalizing { .. } => (crate::contracts::types::JobState::Running, Some(0.97), None, Some(DownloadPhase::Finalizing)),
                    DownloadEvent::Cancelling { .. } => (crate::contracts::types::JobState::Cancelling, None, None, None),
                    DownloadEvent::Succeeded { .. } => (crate::contracts::types::JobState::Succeeded, Some(1.0), None, None),
                    DownloadEvent::Failed { error, .. } => {
                        (crate::contracts::types::JobState::Failed, None, Some(ContractError { code: ErrorCode::Unavailable, message: sanitize_download_error(error), retryable: true }), None)
                    },
                    DownloadEvent::Cancelled { .. } => (crate::contracts::types::JobState::Cancelled, None, None, None),
                };
                let mut envelope = state.event(generation, Event::JobUpdated { job: crate::contracts::types::DownloadJob { id: worker_job.clone(), kind: crate::contracts::types::DownloadKind::Single, state: state_value, track_id: None, progress, phase, current_item: None, generation } });
                envelope.job_id = Some(worker_job.clone());
                state.publish(envelope);
                if let Some(error) = error {
                    let mut envelope = state.event(generation, Event::Error { error });
                    envelope.job_id = Some(worker_job.clone());
                    state.publish(envelope);
                }
                if matches!(event, DownloadEvent::Succeeded { .. } | DownloadEvent::Failed { .. } | DownloadEvent::Cancelled { .. }) {
                    if let Some((key, playlist_id, path)) = state.pending_download_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&worker_job.0) {
                        state.save_in_flight.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                        let (save_state, save_error) = match &event {
                            DownloadEvent::Succeeded { .. } => (SaveStateKind::Saved, None),
                            DownloadEvent::Failed { error, .. } => (SaveStateKind::Failed, Some(sanitize_download_error(error))),
                            DownloadEvent::Cancelled { .. } => (SaveStateKind::Failed, Some("download cancelled".into())),
                            _ => unreachable!(),
                        };
                        state.publish(state.event(generation, Event::SaveState { state: SaveState {
                            key,
                            playlist_id,
                            state: save_state,
                            already_saved: false,
                            path: matches!(save_state, SaveStateKind::Saved).then(|| path.display().to_string()),
                            job_id: Some(worker_job.clone()),
                            error: save_error,
                        }}));
                    }
                }
                if matches!(event, DownloadEvent::Succeeded { .. }) {
                    // A completed download wrote a new audio file into the
                    // library; refresh the snapshot so the song appears in the
                    // app immediately (the legacy Python app called
                    // `_refresh_library()` on completion). Scans are
                    // generation-guarded and coalesce, so repeated downloads
                    // queue at most one follow-up scan.
                    let _ = state.scan_async();
                }
                if matches!(event, DownloadEvent::Succeeded { .. } | DownloadEvent::Failed { .. } | DownloadEvent::Cancelled { .. }) { break; }
            }
        }).is_err() {
            self.downloads.cancel_job(&job.0);
            self.download_requests.lock().unwrap_or_else(|e| e.into_inner()).remove(&job.0);
            return Err(ContractError { code: ErrorCode::Internal, message: "download worker could not start".into(), retryable: true });
        }
        Ok(serde_json::json!({ "job_id": job.0, "generation": generation.0 }))
    }

    fn transfer_export(&self) -> Result<Value, ContractError> {
        let library = self.library();
        let refs: std::collections::HashMap<String, String> = library
            .tracks
            .iter()
            .map(|track| (track.id.0.clone(), crate::transfer::codec::transfer_ref(&track.id.0)))
            .collect();
        let reference = |id: &str| refs.get(id).cloned().unwrap_or_else(|| crate::transfer::codec::transfer_ref(id));
        let mut assigned = BTreeSet::new();
        let playlists = library.playlists.iter().map(|playlist| {
            for id in &playlist.ordered_track_ids { assigned.insert(id.clone()); }
            crate::transfer::codec::Playlist { name: playlist.name.clone(), description: String::new(), track_refs: playlist.ordered_track_ids.iter().map(|id| reference(&id.0)).collect() }
        }).collect::<Vec<_>>();
        let tracks = library.tracks.iter().map(|track| crate::transfer::codec::Track {
            r#ref: reference(&track.id.0), title: track.title.clone(), artist: track.artist.clone().unwrap_or_default(), album: track.album.clone().unwrap_or_default(), duration_ms: track.duration_ms.unwrap_or_default(), source: track.provider.as_ref().map(|source| crate::transfer::codec::Source { provider: source.provider.clone(), id: source.id.clone() }), ambiguity_confirmation_required: track.provider.is_none(),
        }).collect::<Vec<_>>();
        let unassigned_track_refs = library.tracks.iter().filter(|track| !assigned.contains(&track.id)).map(|track| reference(&track.id.0)).collect();
        let manifest = crate::transfer::codec::Manifest { format: crate::transfer::codec::MANIFEST_FORMAT.into(), manifest_version: crate::transfer::codec::MANIFEST_VERSION, scope: "library".into(), created_at: "1970-01-01T00:00:00Z".into(), tracks, playlists, unassigned_track_refs };
        let manifest = crate::transfer::codec::encode(&manifest).map_err(|error| ContractError::invalid(error.to_string()))?;
        Ok(serde_json::json!({ "manifest": manifest }))
    }

    fn transfer_index(&self) -> crate::transfer::provider_index::ProviderIndex {
        let library = self.library();
        let paths = self.track_paths.lock().unwrap_or_else(|e| e.into_inner());
        let provider_metadata = self.provider_metadata.lock().unwrap_or_else(|e| e.into_inner());
        crate::transfer::provider_index::ProviderIndex::new(library.tracks.iter().filter_map(|track| {
            let path = paths.get(&track.id)?.clone();
            let metadata = provider_metadata.get(&path).cloned().unwrap_or_else(|| TrackMetadata {
                title: track.title.clone(),
                artist: track.artist.clone().unwrap_or_default(),
                duration_ms: track.duration_ms.unwrap_or_default(),
                provider: track.provider.as_ref().map(|provider| crate::domain::identity::ProviderIdentity {
                    provider: provider.provider.clone(),
                    id: provider.id.clone(),
                }),
            });
            Some(crate::transfer::provider_index::IndexedTrack { path, metadata })
        }))
    }

    fn transfer_preview(&self, manifest: &str, destination: PathBuf) -> Result<Value, ContractError> {
        self.validate_transfer_destination(&destination)?;
        let manifest = crate::transfer::codec::decode(manifest).map_err(|error| ContractError::invalid(error.to_string()))?;
        let plan = crate::transfer::planner::plan_import(&manifest, &self.transfer_index(), destination);
        let matched = plan.tracks.iter().filter(|track| matches!(track.match_plan, crate::transfer::planner::MatchPlan::Matched(_))).count();
        let ambiguous = plan.tracks.iter().filter(|track| matches!(track.match_plan, crate::transfer::planner::MatchPlan::Ambiguous(_))).count();
        let missing = plan.tracks.iter().filter(|track| matches!(track.match_plan, crate::transfer::planner::MatchPlan::Unresolved)).count();
        let provider_matches = manifest.tracks.iter().filter(|track| track.source.is_some()).count().min(matched);
        Ok(serde_json::json!({ "matched": matched, "ambiguous": ambiguous, "missing": missing, "provider_matches": provider_matches, "unresolved_provider_handoff": missing, "no_deletions": plan.no_deletions }))
    }

    fn transfer_apply(&self, manifest: &str, destination: PathBuf, approvals: std::collections::BTreeMap<String, String>) -> Result<Value, ContractError> {
        self.validate_transfer_destination(&destination)?;
        let manifest = crate::transfer::codec::decode(manifest).map_err(|error| ContractError::invalid(error.to_string()))?;
        // An import can create byte-identical copies in the music root.
        let _mutation_guard = crate::library::mutations::lock_library_file_mutations();
        let plan = crate::transfer::planner::plan_import(&manifest, &self.transfer_index(), &destination);
        let approvals = approvals.into_iter().map(|(key, value)| (key, PathBuf::from(value))).collect();
        let result = crate::transfer::planner::apply_import_plan(&plan, &approvals);
        Ok(serde_json::json!({ "copied": result.copied.len(), "failures": result.failures.len(), "no_deletions": plan.no_deletions }))
    }

    fn playlist_mutation_root(&self) -> Result<PathBuf, ContractError> {
        let root = self.scan_roots().first().cloned().ok_or_else(|| ContractError::invalid("no configured library root"))?;
        std::fs::canonicalize(root).map_err(|_| ContractError { code: ErrorCode::NotFound, message: "configured library root is unavailable".into(), retryable: false })
    }

    fn playlist_name(&self, playlist_id: &PlaylistId) -> Result<String, ContractError> {
        self.library.lock().unwrap_or_else(|e| e.into_inner()).playlists.iter()
            .find(|playlist| &playlist.id == playlist_id).map(|playlist| playlist.name.clone())
            .ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "playlist not found".into(), retryable: false })
    }

    fn schedule_mutation_scan(&self) -> Result<u64, ContractError> {
        self.scan_async().map(|generation| generation.0).map_err(|error| match error {
            SpawnError::AtCapacity => ContractError { code: ErrorCode::Busy, message: "playlist changed, but the library refresh queue is full".into(), retryable: true },
            SpawnError::ShuttingDown => ContractError { code: ErrorCode::ShuttingDown, message: "backend is shutting down".into(), retryable: false },
            SpawnError::ThreadSpawnFailed => ContractError { code: ErrorCode::Internal, message: "playlist changed, but the library refresh could not start".into(), retryable: true },
        })
    }

    fn create_playlist(&self, name: &str) -> Result<Value, ContractError> {
        let service = crate::library::mutations::PlaylistService::new(self.playlist_mutation_root()?); let mut index = crate::library::index::LibraryIndex::default();
        let result = service.create(name, &mut index).map_err(playlist_mutation_error)?; let generation = self.schedule_mutation_scan()?;
        Ok(serde_json::json!({ "name": name.trim(), "path": result.value.display().to_string(), "generation": generation }))
    }

    fn set_playlist_url(&self, playlist_id: &PlaylistId, url: Option<&str>) -> Result<Value, ContractError> {
        let name = self.playlist_name(playlist_id)?;
        let normalized = match url.map(str::trim).filter(|value| !value.is_empty()) {
            Some(value) => Some(crate::download::sync::playlist_url(value).ok_or_else(|| ContractError::invalid("enter a valid YouTube playlist URL"))?),
            None => None,
        };
        let service = crate::library::mutations::PlaylistService::new(self.playlist_mutation_root()?);
        let mut index = crate::library::index::LibraryIndex::default();
        service.set_url(&name, normalized.as_deref(), &mut index).map_err(playlist_mutation_error)?;
        let generation = self.schedule_mutation_scan()?;
        Ok(serde_json::json!({ "playlist_id": playlist_id, "url": normalized, "generation": generation }))
    }

    fn set_playlist_urls(&self, playlist_id: &PlaylistId, urls: &[String]) -> Result<Value, ContractError> {
        if urls.len() > 32 { return Err(ContractError::invalid("a playlist can have at most 32 YouTube sources")); }
        let name = self.playlist_name(playlist_id)?;
        let normalized = urls.iter().map(|url| {
            crate::download::sync::playlist_url(url).ok_or_else(|| ContractError::invalid("enter a valid YouTube playlist URL"))
        }).collect::<Result<Vec<_>, _>>()?;
        let service = crate::library::mutations::PlaylistService::new(self.playlist_mutation_root()?);
        let mut index = crate::library::index::LibraryIndex::default();
        let sources = service.set_urls(&name, &normalized, &mut index).map_err(playlist_mutation_error)?.value;
        let generation = self.schedule_mutation_scan()?;
        Ok(serde_json::json!({ "playlist_id": playlist_id, "urls": sources, "generation": generation }))
    }

    fn playlist_sync_sources(&self, playlist_id: &PlaylistId) -> Result<Value, ContractError> {
        let name = self.playlist_name(playlist_id)?;
        let service = crate::library::mutations::PlaylistService::new(self.playlist_mutation_root()?);
        let urls = service.playlist_sync_sources(&name).map_err(playlist_mutation_error)?;
        Ok(serde_json::json!({ "urls": urls }))
    }

    fn sync_playlist(&self, playlist_id: &PlaylistId) -> Result<Value, ContractError> {
        let name = self.playlist_name(playlist_id)?;
        let root = self.playlist_mutation_root()?;
        let service = crate::library::mutations::PlaylistService::new(&root);
        let urls = service.playlist_sync_sources(&name).map_err(playlist_mutation_error)?;
        if urls.is_empty() { return Err(ContractError::invalid("add a YouTube playlist URL before syncing")); }
        let destination = std::fs::canonicalize(root.join(&name)).map_err(|_| ContractError { code: ErrorCode::NotFound, message: "playlist folder is unavailable".into(), retryable: false })?;
        if !destination.starts_with(&root) { return Err(ContractError::invalid("playlist destination is unsafe")); }
        let helper = self.bundle_helper.lock().unwrap_or_else(|e| e.into_inner()).clone()
            .ok_or_else(|| ContractError { code: ErrorCode::Unavailable, message: "bundled download helper is unavailable".into(), retryable: false })?;
        let ytdlp = self.discover_ytdlp().map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: false })?;
        let cookies_browser = self.youtube_cookies_browser.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let _admission = self.media_download_admission.lock().unwrap_or_else(|e| e.into_inner());
        if self.downloads.is_busy() || self.playlist_sync_active.swap(true, Ordering::AcqRel) {
            return Err(ContractError { code: ErrorCode::Busy, message: "another download is already running".into(), retryable: true });
        }
        let generation = self.next_generation();
        let job_id = JobId(format!("sync-{}", generation.0));
        let spec = self.generation(job_id.0.clone(), generation);
        let state = self.clone();
        let worker_job = job_id.clone();
        let worker_root = root.clone();
        let active = PlaylistSyncGuard(self.playlist_sync_active.clone());
        self.submit(spec, move |token| {
            let _active = active;
            state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Running, Some(0.0), None);
            let outcome = (|| -> Result<(usize, usize, Option<String>), String> {
                let mut entries = Vec::new();
                let mut seen_video_ids = std::collections::HashSet::new();
                for (source_index, url) in urls.iter().enumerate() {
                    let source_entries = crate::download::search::playlist_entries_with_browser_fallback(&state.supervisor, &ytdlp, url, cookies_browser.as_deref(), &token)
                        .map_err(|error| if error.starts_with("YouTube could not access this playlist") {
                            format!("{error} (source {})", source_index + 1)
                        } else {
                            format!("playlist source {} lookup failed: {error}", source_index + 1)
                        })?;
                    for entry in source_entries {
                        if entry.id.as_ref().is_some_and(|id| !seen_video_ids.insert(id.clone())) { continue; }
                        entries.push(entry);
                    }
                }
                let mut sync_state = crate::download::sync::PlaylistSyncState::load(&destination)?;
                let mut review_state = crate::download::sync::PlaylistSyncReviewState::load(&destination)?;
                let mut markers = crate::download::markers::Markers::load(&destination);
                let migrated = sync_state.migrate_legacy_unavailable(&destination, &entries, &markers);
                let pruned = sync_state.prune_unresolved(&entries, &markers);
                let review_pruned = review_state.prune(&entries);
                if migrated || pruned { sync_state.save(&destination)?; }
                if review_pruned { review_state.save(&destination)?; }
                crate::download::sync::reconcile_unresolved_local_matches(
                    &worker_root, &destination, &entries, &mut sync_state, &mut markers,
                )?;
                let items = crate::download::sync::plan_with_review_state(
                    &worker_root, &destination, &entries, &sync_state, &review_state,
                );
                if items.is_empty() { return Ok((0, 0, None)); }
                let total = items.len();
                let mut started = 0usize;
                let worker_home = download_worker_home(&worker_root, &worker_job.0, generation.0);
                std::fs::create_dir_all(&worker_home).map_err(|error| format!("download worker home is unavailable: {error}"))?;
                let mut log_error = None;
                let result = crate::download::sync::sync_sequential_observed_with_state(&destination, &items, &token, &mut sync_state, |item, item_token| {
                    let item_index = started;
                    started += 1;
                    state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Running, Some(item_index as f32 / total as f32), Some(&item.entry.title));
                    let source = item.source_override.as_ref().map(|source| source.url.as_str()).or(item.entry.url.as_deref()).ok_or_else(|| "playlist entry has no download URL".to_string())?;
                    crate::download::workflows::run_download_helper(&helper, &item.destination, source, &worker_home, item_token, &|fraction| {
                        state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Running, Some(((item_index as f32 + fraction) / total as f32).clamp(0.0, 0.99)), Some(&item.entry.title));
                    })
                }, |entry, item_outcome| {
                    let safe_outcome = match item_outcome {
                        crate::download::sync::ItemOutcome::Unavailable(reason) => crate::download::sync::ItemOutcome::Unavailable(sanitize_download_error(reason)),
                        crate::download::sync::ItemOutcome::Failed(reason) => crate::download::sync::ItemOutcome::Failed(sanitize_download_error(reason)),
                        crate::download::sync::ItemOutcome::PermanentFailure(reason) => crate::download::sync::ItemOutcome::PermanentFailure(sanitize_download_error(reason)),
                        other => other.clone(),
                    };
                    let source_id = entry.source_override.as_ref().map(|source| source.video_id.as_str()).or(entry.entry.id.as_deref());
                    if let Err(error) = crate::download::sync::append_log_with_source(&destination, &entry.entry, source_id, &safe_outcome) {
                        log_error.get_or_insert(error);
                    }
                });
                let _ = std::fs::remove_dir_all(&worker_home);
                let downloaded = result.outcomes.iter().filter(|(_, item)| matches!(item, crate::download::sync::ItemOutcome::Downloaded)).count();
                if let Some(error) = result.state_warnings.first() {
                    log_error.get_or_insert(format!("downloaded audio but could not clear its unresolved source state: {error}"));
                }
                if let Some(error) = log_error {
                    if downloaded > 0 { let _ = state.scan_async(); }
                    return Err(error);
                }
                let failed = result.outcomes.iter().filter(|(_, item)| matches!(item, crate::download::sync::ItemOutcome::Failed(_) | crate::download::sync::ItemOutcome::PermanentFailure(_))).count();
                let first_failure = result.outcomes.iter().find_map(|(id, item)| match item {
                    crate::download::sync::ItemOutcome::Failed(reason) | crate::download::sync::ItemOutcome::PermanentFailure(reason) => Some(format!("{}: {}", entries.iter().find(|entry| entry.id.as_deref() == Some(id)).map_or(id.as_str(), |entry| entry.title.as_str()), sanitize_download_error(reason))),
                    _ => None,
                });
                if result.cancelled || token.is_cancelled() { Err("cancelled".into()) } else { Ok((downloaded, failed, first_failure)) }
            })();
            match outcome {
                Err(error) if token.is_cancelled() || error == "cancelled" => state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Cancelled, None, None),
                Err(error) => {
                    state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Failed, None, None);
                    let mut envelope = state.event(generation, Event::Error { error: ContractError { code: ErrorCode::Unavailable, message: sanitize_download_error(&error), retryable: true } });
                    envelope.job_id = Some(worker_job.clone()); state.publish(envelope);
                }
                Ok((downloaded, failed, first_failure)) if failed > 0 => {
                    if downloaded > 0 { let _ = state.scan_async(); }
                    state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Failed, None, None);
                    let detail = first_failure.map(|reason| format!(". First failure: {reason}. View sync errors for details")).unwrap_or_default();
                    let mut envelope = state.event(generation, Event::Error { error: ContractError { code: ErrorCode::Unavailable, message: format!("playlist sync downloaded {downloaded} and failed {failed}{detail}"), retryable: true } });
                    envelope.job_id = Some(worker_job.clone()); state.publish(envelope);
                }
                Ok((downloaded, _, _)) => {
                    if downloaded > 0 { let _ = state.scan_async(); }
                    state.publish_sync_job(&worker_job, generation, crate::contracts::types::JobState::Succeeded, Some(1.0), None);
                }
            }
        }).map_err(|error| match error {
            SpawnError::AtCapacity => ContractError { code: ErrorCode::Busy, message: "task capacity is full".into(), retryable: true },
            SpawnError::ShuttingDown => ContractError { code: ErrorCode::ShuttingDown, message: "backend is shutting down".into(), retryable: false },
            SpawnError::ThreadSpawnFailed => ContractError { code: ErrorCode::Internal, message: "playlist sync worker could not start".into(), retryable: true },
        })?;
        Ok(serde_json::json!({ "job_id": job_id, "playlist": name }))
    }

    fn playlist_sync_log(&self, playlist_id: &PlaylistId) -> Result<Value, ContractError> {
        let destination = self.playlist_sync_folder(playlist_id)?;
        let entries = crate::download::sync::read_log(&destination).map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        Ok(serde_json::json!({ "entries": entries }))
    }

    fn playlist_sync_folder(&self, playlist_id: &PlaylistId) -> Result<PathBuf, ContractError> {
        let name = self.playlist_name(playlist_id)?;
        let root = self.playlist_mutation_root()?;
        let destination = std::fs::canonicalize(root.join(name)).map_err(|_| ContractError { code: ErrorCode::NotFound, message: "playlist folder is unavailable".into(), retryable: false })?;
        if !destination.starts_with(&root) { return Err(ContractError::invalid("playlist destination is unsafe")); }
        Ok(destination)
    }

    fn playlist_sync_review_summary(&self) -> Result<Value, ContractError> {
        let snapshot = self.library();
        let root = match self.playlist_mutation_root() {
            Ok(root) => root,
            Err(_) if snapshot.playlists.is_empty() => return Ok(serde_json::json!({ "entries": [] })),
            Err(error) => return Err(error),
        };
        let mut entries = Vec::new();
        for playlist in snapshot.playlists {
            let Ok(folder) = self.playlist_sync_folder(&playlist.id) else { continue; };
            let sync_state = crate::download::sync::PlaylistSyncState::load(&folder)
                .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
            let review_state = crate::download::sync::PlaylistSyncReviewState::load(&folder)
                .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
            let markers = crate::download::markers::Markers::load(&folder);
            let unresolved_count = sync_state.unresolved.keys()
                .filter(|id| !markers.successful.contains(*id)
                    && !review_state.is_dismissed(id)
                    && !review_state.replacement_exists(&root, id))
                .count() as u64;
            if playlist.url.is_some() || unresolved_count > 0 {
                entries.push(crate::contracts::types::PlaylistSyncReviewSummary {
                    playlist_id: playlist.id, name: playlist.name, url: playlist.url, unresolved_count,
                });
            }
        }
        Ok(serde_json::json!({ "entries": entries }))
    }

    fn playlist_sync_issues(&self, playlist_id: &PlaylistId) -> Result<Value, ContractError> {
        let folder = self.playlist_sync_folder(playlist_id)?;
        let root = self.playlist_mutation_root()?;
        let target_playlist = self.playlist_name(playlist_id)?;
        let library = self.library();
        let local_track_ids: std::collections::HashSet<String> = self.track_paths.lock().unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, path)| path.starts_with(&root))
            .map(|(id, _)| id.0.clone())
            .collect();
        let mut state = crate::download::sync::PlaylistSyncState::load(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let review_state = crate::download::sync::PlaylistSyncReviewState::load(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let mut markers = crate::download::markers::Markers::load(&folder);
        let unresolved_entries: Vec<crate::download::sync::PlaylistEntry> = state.unresolved.values()
            .map(|issue| crate::download::sync::PlaylistEntry {
                id: Some(issue.video_id.clone()), title: issue.title.clone(), channel: issue.channel.clone(),
                duration_secs: issue.duration_secs, url: None,
            })
            .collect();
        crate::download::sync::reconcile_unresolved_local_matches(
            &root, &folder, &unresolved_entries, &mut state, &mut markers,
        ).map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let entries: Vec<crate::contracts::types::PlaylistSyncIssue> = state.unresolved.values()
            .filter(|issue| !markers.successful.contains(&issue.video_id)
                && !review_state.is_dismissed(&issue.video_id)
                && !review_state.replacement_exists(&root, &issue.video_id))
            .map(|issue| crate::contracts::types::PlaylistSyncIssue {
                video_id: issue.video_id.clone(), title: issue.title.clone(), channel: issue.channel.clone(),
                duration_secs: issue.duration_secs, reason: issue.reason.clone(),
                attempted_source_id: issue.attempted_source_id.clone(),
                selected_source_id: state.sources.get(&issue.video_id).map(|source| source.video_id.clone()),
                retry_pending: state.sources.get(&issue.video_id).is_some_and(|source| source.retry_pending),
                updated_at_ms: issue.updated_at_ms,
                local_matches: crate::download::sync::local_replacement_matches(
                    &issue.title, issue.channel.as_deref(), &target_playlist, &library,
                ).into_iter().filter(|candidate| local_track_ids.contains(&candidate.track_id.0)).collect(),
            })
            .collect();
        Ok(serde_json::json!({ "entries": entries }))
    }

    fn playlist_sync_candidates(&self, playlist_id: &PlaylistId, video_id: &str) -> Result<Value, ContractError> {
        let folder = self.playlist_sync_folder(playlist_id)?;
        let sync_state = crate::download::sync::PlaylistSyncState::load(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let issue = sync_state.unresolved.get(video_id)
            .ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "unresolved playlist entry not found".into(), retryable: false })?;
        if crate::download::markers::Markers::load(&folder).successful.contains(video_id) {
            return Err(ContractError { code: ErrorCode::NotFound, message: "playlist entry is already synced".into(), retryable: false });
        }
        let query = [issue.title.as_str(), issue.channel.as_deref().unwrap_or("")].into_iter()
            .filter(|part| !part.trim().is_empty()).collect::<Vec<_>>().join(" ");
        let found = match crate::download::search::search_youtube_web(&query, 10) {
            Ok(found) if !found.is_empty() => found,
            web_result => {
                let ytdlp = self.discover_ytdlp().map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: false })?;
                match crate::download::search::search_provider(&ytdlp, "youtube", &query, 10) {
                    Ok(found) => found,
                    Err(error) => {
                        let web_error = web_result.err().unwrap_or_else(|| "YouTube search returned no candidates".into());
                        return Err(ContractError { code: ErrorCode::Unavailable, message: format!("candidate search failed: {web_error}; {error}"), retryable: true });
                    }
                }
            }
        };
        let candidates: Vec<crate::contracts::types::PlaylistSyncCandidate> = found.into_iter().filter_map(|result| {
            if result.title.trim().is_empty() { return None; }
            let url = result.url.as_deref()?;
            let video_id = crate::download::search::youtube_video_id(url)?;
            let canonical_url = crate::download::sync::youtube_watch_url(&video_id)?;
            Some(crate::contracts::types::PlaylistSyncCandidate {
                video_id, title: result.title.trim().to_owned(),
                channel: result.artist.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()),
                duration: result.duration.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()),
                thumbnail_url: result.thumbnail_url.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty()),
                url: canonical_url,
            })
        }).collect();
        serde_json::to_value(candidates).map_err(|error| ContractError { code: ErrorCode::Internal, message: format!("playlist candidates could not be encoded: {error}"), retryable: false })
    }

    fn playlist_sync_select_source(&self, playlist_id: &PlaylistId, video_id: &str, source_video_id: &str) -> Result<Value, ContractError> {
        let folder = self.playlist_sync_folder(playlist_id)?;
        let mut sync_state = crate::download::sync::PlaylistSyncState::load(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        if !sync_state.unresolved.contains_key(video_id) {
            return Err(ContractError { code: ErrorCode::NotFound, message: "unresolved playlist entry not found".into(), retryable: false });
        }
        if crate::download::markers::Markers::load(&folder).successful.contains(video_id) {
            return Err(ContractError { code: ErrorCode::NotFound, message: "playlist entry is already synced".into(), retryable: false });
        }
        sync_state.select_source(video_id, source_video_id).map_err(ContractError::invalid)?;
        sync_state.save(&folder).map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let source = sync_state.sources.get(video_id).expect("source mapping was inserted");
        Ok(serde_json::json!({ "video_id": video_id, "source_video_id": source.video_id, "url": source.url }))
    }

    fn playlist_sync_resolve_issue(
        &self,
        playlist_id: &PlaylistId,
        video_id: &str,
        replacement_track_id: Option<&TrackId>,
    ) -> Result<Value, ContractError> {
        let folder = self.playlist_sync_folder(playlist_id)?;
        let root = self.playlist_mutation_root()?;
        let sync_state = crate::download::sync::PlaylistSyncState::load(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        let issue = sync_state.unresolved.get(video_id)
            .ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "unresolved playlist entry not found".into(), retryable: false })?;
        if crate::download::markers::Markers::load(&folder).successful.contains(video_id) {
            return Err(ContractError { code: ErrorCode::NotFound, message: "unresolved playlist entry not found".into(), retryable: false });
        }

        let mut review_state = crate::download::sync::PlaylistSyncReviewState::load(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        match replacement_track_id {
            Some(track_id) => {
                let library = self.library();
                let target_playlist = self.playlist_name(playlist_id)?;
                let title_match = crate::download::sync::local_replacement_matches(
                    &issue.title, issue.channel.as_deref(), &target_playlist, &library,
                ).iter().any(|candidate| candidate.track_id == *track_id);
                if !title_match {
                    return Err(ContractError::invalid("choose a local track with a matching song title"));
                }
                let path = self.track_paths.lock().unwrap_or_else(|e| e.into_inner())
                    .get(track_id).cloned()
                    .ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "replacement track is no longer in the library".into(), retryable: true })?;
                let relative = crate::download::sync::PlaylistSyncReviewState::replacement_relative_path(&root, &path)
                    .map_err(ContractError::invalid)?;
                review_state.replace(video_id, relative).map_err(ContractError::invalid)?;
            }
            None => review_state.dismiss(video_id).map_err(ContractError::invalid)?,
        }
        review_state.save(&folder)
            .map_err(|message| ContractError { code: ErrorCode::Unavailable, message, retryable: true })?;
        Ok(serde_json::json!({ "resolved": video_id }))
    }

    fn publish_sync_job(&self, job_id: &JobId, generation: Generation, job_state: crate::contracts::types::JobState, progress: Option<f32>, current_item: Option<&str>) {
        let mut envelope = self.event(generation, Event::JobUpdated { job: crate::contracts::types::DownloadJob {
            id: job_id.clone(), kind: crate::contracts::types::DownloadKind::Sync, state: job_state,
            track_id: None, progress, phase: None, current_item: current_item.map(str::to_owned), generation,
        }});
        envelope.job_id = Some(job_id.clone()); self.publish(envelope);
    }

    fn delete_playlist(&self, playlist_id: &PlaylistId, review_id: Option<&str>) -> Result<Value, ContractError> {
        let _admission = self.media_download_admission.lock().unwrap_or_else(|error| error.into_inner());
        if self.downloads.is_busy() || self.playlist_sync_active.load(Ordering::Acquire) {
            return Err(ContractError { code: ErrorCode::Busy, message: "wait for active downloads or playlist syncs to finish before deleting music".into(), retryable: true });
        }
        let name = self.playlist_name(playlist_id)?;
        let root = self.playlist_mutation_root()?;
        let service = crate::library::mutations::PlaylistService::new(&root);
        let result = service.delete_with_review(&name, &self.scan_roots(), review_id).map_err(playlist_mutation_error)?;
        if result.needs_confirmation { return Ok(safe_delete_response(result, None)); }
        let generation = self.schedule_mutation_scan()?;
        Ok(safe_delete_response(result, Some(generation)))
    }

    fn add_tracks_to_playlist(&self, track_ids: &[TrackId], playlist_id: &PlaylistId) -> Result<Value, ContractError> {
        if track_ids.is_empty() { return Err(ContractError::invalid("choose at least one track")); }
        // Create-and-add can arrive before the empty folder's scan publishes;
        // only the non-destructive add path may resolve that stable id early.
        let name = self.playlist_name(playlist_id).or_else(|_| playlist_id.0.strip_prefix("playlist:").map(str::to_owned).ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "playlist not found".into(), retryable: false }))?;
        let paths = { let map = self.track_paths.lock().unwrap_or_else(|e| e.into_inner()); track_ids.iter().map(|id| map.get(id).cloned().ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "one or more tracks are no longer in the library".into(), retryable: true })).collect::<Result<Vec<_>, _>>()? };
        let service = crate::library::mutations::PlaylistService::new(self.playlist_mutation_root()?); let mut index = crate::library::index::LibraryIndex::default();
        let result = service.add_files(&paths, &name, &mut index).map_err(playlist_mutation_error)?;
        let copied_favorites = {
            let mut favorites = self.favorites.lock().unwrap_or_else(|e| e.into_inner());
            let targets = result.value.copied_paths.iter()
                .filter(|(source, _)| favorites.contains(source))
                .map(|(_, target)| target.clone())
                .collect::<Vec<_>>();
            for target in &targets { favorites.set(target, true); }
            targets
        };
        if !copied_favorites.is_empty() { self.persist_favorites(); }
        let generation = self.schedule_mutation_scan()?;
        Ok(serde_json::json!({ "playlist": name, "copied": result.value.copied, "failed": result.value.failed, "generation": generation }))
    }

    fn delete_tracks(&self, track_ids: &[TrackId], review_id: Option<&str>) -> Result<Value, ContractError> {
        if track_ids.is_empty() { return Err(ContractError::invalid("choose at least one track")); }
        let _admission = self.media_download_admission.lock().unwrap_or_else(|error| error.into_inner());
        if self.downloads.is_busy() || self.playlist_sync_active.load(Ordering::Acquire) {
            return Err(ContractError { code: ErrorCode::Busy, message: "wait for active downloads or playlist syncs to finish before deleting music".into(), retryable: true });
        }
        let paths = { let map = self.track_paths.lock().unwrap_or_else(|e| e.into_inner()); track_ids.iter().map(|id| map.get(id).cloned().ok_or_else(|| ContractError { code: ErrorCode::NotFound, message: "one or more tracks are no longer in the library".into(), retryable: true })).collect::<Result<Vec<_>, _>>()? };
        let result = crate::library::mutations::delete_files_safely(&paths, &self.scan_roots(), review_id).map_err(playlist_mutation_error)?;
        if result.needs_confirmation { return Ok(safe_delete_response(result, None)); }
        // Optimistic snapshot so the rows disappear immediately in every view.
        // The follow-up scan reconciles playlist membership from disk; without
        // this the UI waited on a slow scan and reads as "delete did nothing".
        {
            let removed: std::collections::HashSet<&TrackId> = track_ids.iter().collect();
            let mut library = self.library.lock().unwrap_or_else(|e| e.into_inner());
            library.tracks.retain(|track| !removed.contains(&track.id));
            for playlist in library.playlists.iter_mut() {
                playlist.ordered_track_ids.retain(|id| !removed.contains(id));
            }
            let generation = self.next_generation();
            library.generation = generation;
            let snapshot = library.clone();
            drop(library);
            self.publish(self.event(snapshot.generation, Event::LibrarySnapshot { snapshot }));
        }
        let generation = self.schedule_mutation_scan()?;
        Ok(safe_delete_response(result, Some(generation)))
    }

    /// Rename a library file so its filename metadata matches the user-edited
    /// artist/title. The scanner derives identity from `Artist - Title.ext`, so
    /// this is the only durable way to correct a mis-named download.
    fn edit_track_metadata(
        &self,
        track_id: TrackId,
        artist: &str,
        title: &str,
    ) -> Result<Value, ContractError> {
        let title = sanitize_track_stem(title);
        if title.is_empty() {
            return Err(ContractError::invalid("title cannot be empty"));
        }
        let artist = sanitize_track_stem(artist);
        let path = self
            .track_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&track_id)
            .cloned()
            .ok_or_else(|| ContractError {
                code: ErrorCode::NotFound,
                message: "track is not available locally".into(),
                retryable: false,
            })?;
        let path = validate_library_path(self, &path, true)?;
        let current_track = self.library().tracks.into_iter().find(|track| track.id == track_id);
        let mut song_metadata = self.provider_metadata.lock().unwrap_or_else(|e| e.into_inner())
            .get(&path).cloned().or_else(|| current_track.as_ref().map(|track| TrackMetadata {
                title: track.title.clone(),
                artist: track.artist.clone().unwrap_or_default(),
                duration_ms: track.duration_ms.unwrap_or_default(),
                provider: track.provider.as_ref().map(|provider| crate::domain::identity::ProviderIdentity {
                    provider: provider.provider.clone(),
                    id: provider.id.clone(),
                }),
            })).unwrap_or_else(|| crate::domain::identity::filename_metadata(&path.to_string_lossy()));
        song_metadata.title = title.clone();
        song_metadata.artist = artist.clone();
        let metadata_fallback = crate::library::metadata::TrackRecord {
            added_ms: current_track.as_ref().and_then(|track| track.added_ms)
                .or_else(|| crate::library::metadata::file_modified_ms(&path)),
            song: song_metadata.clone(),
            album: current_track.as_ref().and_then(|track| track.album.clone()),
        };
        let parent = path.parent().ok_or_else(|| ContractError::invalid("track file has no parent directory"))?;
        let stem = if artist.is_empty() { title.clone() } else { format!("{artist} - {title}") };
        let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("");
        let new_name = if extension.is_empty() { stem.clone() } else { format!("{stem}.{extension}") };
        let new_path = parent.join(&new_name);
        if new_path.as_os_str().is_empty() || new_path.to_string_lossy().chars().any(char::is_control) {
            return Err(ContractError::invalid("new track name is unsafe"));
        }
        // A case-only rename resolves to the same file on macOS' default
        // case-insensitive filesystem, so it must not be rejected as a collision.
        let case_only = new_path.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
        if new_path != path {
            let _mutation_guard = crate::library::mutations::lock_library_file_mutations();
            if new_path.exists() && !case_only {
                return Err(ContractError::invalid("a file with that name already exists"));
            }
            std::fs::rename(&path, &new_path).map_err(|error| ContractError {
                code: ErrorCode::Internal,
                message: format!("could not rename track: {error}"),
                retryable: true,
            })?;
            let mut favorites = self.favorites.lock().unwrap_or_else(|e| e.into_inner());
            if favorites.contains(&path) {
                favorites.set(&path, false);
                favorites.set(&new_path, true);
            }
            let roots = self.scan_roots();
            if let Some(root) = roots.iter().filter(|root| new_path.starts_with(root)).max_by_key(|root| root.components().count()) {
                match crate::library::metadata::TrackMetadataStore::load(root) {
                    Ok(mut metadata) => {
                        if let Err(error) = metadata.move_path(root, &path, &new_path, metadata_fallback.clone())
                            .and_then(|()| metadata.save(root))
                        {
                            eprintln!("[luno-library] could not preserve metadata through rename: {error}");
                        }
                    }
                    Err(error) => eprintln!("[luno-library] could not read portable metadata for rename: {error}"),
                }
            }
            let mut provider_metadata = self.provider_metadata.lock().unwrap_or_else(|e| e.into_inner());
            provider_metadata.remove(&path);
            provider_metadata.insert(new_path.clone(), song_metadata);
        }
        // Optimistic snapshot so the row reflects the new name immediately; the
        // follow-up scan swaps the filename-derived id and reconciles membership.
        {
            let mut library = self.library.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(track) = library.tracks.iter_mut().find(|track| track.id == track_id) {
                track.title = title.clone();
                track.artist = (!artist.is_empty()).then_some(artist.clone());
            }
            let generation = self.next_generation();
            library.generation = generation;
            let snapshot = library.clone();
            drop(library);
            self.publish(self.event(snapshot.generation, Event::LibrarySnapshot { snapshot }));
        }
        let generation = self.schedule_mutation_scan()?;
        Ok(serde_json::json!({
            "path": new_path.display().to_string(),
            "title": title,
            "artist": artist,
            "generation": generation,
        }))
    }

    fn validate_transfer_destination(&self, destination: &PathBuf) -> Result<(), ContractError> {
        let roots = self.scan_roots();
        let root = roots.first().ok_or_else(|| ContractError::invalid("no configured library root"))?;
        let root = std::fs::canonicalize(root).map_err(|_| ContractError { code: ErrorCode::NotFound, message: "configured library root is unavailable".into(), retryable: false })?;
        let destination = std::fs::canonicalize(destination).map_err(|_| ContractError::invalid("transfer destination is unavailable"))?;
        if destination.starts_with(root) { Ok(()) } else { Err(ContractError::invalid("transfer destination is outside the configured library")) }
    }

    fn promote_audio_output(
        &self,
        temporary: PathBuf,
        destination: PathBuf,
    ) -> Result<Value, ContractError> {
        if temporary.as_os_str().is_empty() || destination.as_os_str().is_empty() {
            return Err(ContractError::invalid("promotion paths must not be empty"));
        }
        let configured_root = self
            .scan_roots()
            .first()
            .cloned()
            .ok_or_else(|| ContractError::invalid("no configured library root"))?;
        let root = std::fs::canonicalize(&configured_root).map_err(|_| ContractError {
            code: ErrorCode::NotFound,
            message: "configured library root is unavailable".into(),
            retryable: false,
        })?;
        let parent = destination.parent().ok_or_else(|| {
            ContractError::invalid("promotion destination must name a file")
        })?;
        let canonical_parent = std::fs::canonicalize(parent).map_err(|_| {
            ContractError::invalid("promotion destination directory is unavailable")
        })?;
        if !canonical_parent.starts_with(&root)
            || destination.file_name().is_none_or(|name| name.is_empty())
        {
            return Err(ContractError::invalid(
                "promotion destination is outside the configured library",
            ));
        }
        // This command promotes into the scanned library, so serialize its
        // final rename with duplicate checks and other library mutations.
        let _mutation_guard = crate::library::mutations::lock_library_file_mutations();
        promote_output(
            &temporary,
            &destination,
            Validation::audio(),
            CollisionPolicy::Reject,
            None,
        )
        .map(|receipt| serde_json::json!({ "path": receipt.path, "bytes": receipt.bytes }))
        .map_err(Self::promotion_error)
    }

fn promotion_error(error: PromotionError) -> ContractError {
        match error {
            PromotionError::Cancelled => ContractError {
                code: ErrorCode::Cancelled,
                message: "audio promotion was cancelled".into(),
                retryable: false,
            },
            PromotionError::Collision(_) => ContractError {
                code: ErrorCode::Busy,
                message: "promotion destination already exists".into(),
                retryable: false,
            },
            PromotionError::InvalidOutput(message) => ContractError::invalid(message),
            PromotionError::Io(error) => ContractError {
                code: if error.kind() == std::io::ErrorKind::NotFound {
                    ErrorCode::NotFound
                } else {
                    ErrorCode::Internal
                },
                message: "audio promotion could not complete".into(),
                retryable: error.kind() != std::io::ErrorKind::NotFound,
            },
        }
    }

    fn toggle_favorite(&self, track_id: TrackId) -> Result<Value, ContractError> {
        let path = self
            .track_paths
            .lock()
            .unwrap()
            .get(&track_id)
            .cloned()
            .ok_or_else(|| ContractError {
                code: ErrorCode::NotFound,
                message: "track is not available locally".into(),
                retryable: false,
            })?;
        let favorite = {
            let mut favorites = self.favorites.lock().unwrap_or_else(|e| e.into_inner());
            let next = !favorites.contains(&path);
            favorites.set(&path, next);
            next
        };
        // Favorite state is a track-level change, not a new library scan.
        // Keeping the scan generation stable preserves visible row durations
        // and avoids invalidating every list row for one star toggle.
        {
            let mut library = self.library.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(track) = library.tracks.iter_mut().find(|track| track.id == track_id) {
                track.favorite = favorite;
            }
            let generation = library.generation;
            self.publish(self.event(generation, Event::TrackFavoriteChanged { track_id: track_id.clone(), favorite }));
        }
        // Persist so the choice survives restarts. Merge semantics keep other
        // prefs intact; failures are non-fatal (in-memory state already won).
        self.persist_favorites();
        Ok(serde_json::json!({ "favorite": favorite }))
    }

    fn persist_favorites(&self) {
        let Some(home) = self.settings_home.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return; };
        let settings = crate::contracts::types::SettingsInput {
            music_root: None,
            auto_discovery: None,
            volume: None,
            sleep_timer: None,
            global_keys: None,
            favorite_songs: self.favorites.lock().unwrap_or_else(|e| e.into_inner()).paths().map(str::to_owned).collect(),
            video_mode: None,
            youtube_cookies_browser: None,
        };
        let _ = self.save_settings(home, settings);
    }

    pub fn record_recent(&self, track_id: TrackId) {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|id| id != &track_id);
        recent.insert(0, track_id);
        recent.truncate(100);
    }

    #[cfg(target_os = "macos")]
    fn playback_error(error: BackendError) -> ContractError {
        let code = match error {
            BackendError::InvalidSeek(_) => ErrorCode::InvalidRequest,
            BackendError::NotLoaded => ErrorCode::NotFound,
            BackendError::UnsupportedFormat(_)
            | BackendError::Io(_)
            | BackendError::Decode(_)
            | BackendError::Device(_)
            | BackendError::Cancelled => ErrorCode::Unavailable,
        };
        ContractError {
            code,
            message: error.to_string(),
            retryable: matches!(code, ErrorCode::Unavailable),
        }
    }

    #[cfg(target_os = "macos")]
    fn recover_from_backend_error(&self, error: BackendError) {
        let mut owner = self.playback_owner_lock();
        let playback_owner = Self::advance_playback_owner(&mut owner);
        self.tasks.cancel_key("playback-heartbeat");
        self.recover_from_backend_error_with_owner(error, playback_owner);
    }

    #[cfg(target_os = "macos")]
    fn recover_from_backend_error_if_owner(&self, error: BackendError, expected_owner: u64) -> bool {
        let mut owner = self.playback_owner_lock();
        if *owner != expected_owner { return false; }
        let recovery_owner = Self::advance_playback_owner(&mut owner);
        self.tasks.cancel_key("playback-heartbeat");
        self.recover_from_backend_error_with_owner(error, recovery_owner);
        true
    }

    #[cfg(target_os = "macos")]
    fn recover_from_backend_error_with_owner(&self, error: BackendError, playback_owner: u64) {
        let contract = Self::playback_error(error);
        self.publish(self.event(self.library().generation, Event::Error { error: contract }));
        let action = self.recovery.lock().unwrap_or_else(|e| e.into_inner()).record_failure();
        if matches!(action, crate::playback::recovery::RecoveryAction::Stop) {
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Failed;
            self.publish_queue_snapshot();
        } else {
            let _ = self.next_track_with_owner(playback_owner);
        }
    }

    fn playback_snapshot(
        &self,
        status: crate::contracts::types::PlaybackStatus,
        position: Duration,
        duration: Option<Duration>,
    ) -> crate::contracts::types::PlaybackSnapshot {
        let queue = self.playback.lock().unwrap_or_else(|e| e.into_inner());
        let revision = queue.revision();
        // Ship the queue only when the client has not seen this revision. The
        // heartbeat and transport acknowledgements otherwise stay O(1) even
        // with a 10 000-track playback context.
        let include_queue = revision != self.queue_revision_published.load(Ordering::Acquire);
        let queue_ids = include_queue.then(|| queue.queue().to_vec());
        if include_queue {
            self.queue_revision_published.store(revision, Ordering::Release);
        }
        let current_index = queue.current_index().map(|index| index as u32);
        let shuffle = queue.shuffle();
        let repeat = match queue.repeat() {
            crate::playback::queue::RepeatMode::Off => ContractRepeatMode::Off,
            crate::playback::queue::RepeatMode::One => ContractRepeatMode::One,
            crate::playback::queue::RepeatMode::All => ContractRepeatMode::All,
        };
        drop(queue);
        let audible_track_id = if matches!(status, crate::contracts::types::PlaybackStatus::Playing | crate::contracts::types::PlaybackStatus::Paused) {
            self.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone()
        } else {
            None
        };
        crate::contracts::types::PlaybackSnapshot {
            queue: queue_ids,
            current_index,
            audible_track_id,
            shuffle,
            repeat,
            position_ms: position.as_millis().min(u64::MAX as u128) as u64,
            duration_ms: duration.map(|value| value.as_millis().min(u64::MAX as u128) as u64),
            status,
            generation: self.next_generation(),
        }
    }

    fn publish_playback(
        &self,
        snapshot: crate::contracts::types::PlaybackSnapshot,
        track: Option<TrackId>,
    ) {
        let snapshot_generation = snapshot.generation;
        // Update the OS Now Playing session in lockstep with the backend
        // snapshot so media keys keep routing to Luno during playback.
        #[cfg(target_os = "macos")]
        self.publish_now_playing(&snapshot, track.as_ref());
        self.publish(self.event(snapshot_generation, Event::PlaybackSnapshot { snapshot }));
        if let Some(track_id) = track {
            // TrackStarted rides the same generation as its snapshot so the
            // frontend's stale-event filter never drops it (playback domain
            // generation outruns the library generation during heartbeats).
            self.publish(self.event(snapshot_generation, Event::TrackStarted { track_id }));
        }
    }

    fn play_statistics_snapshot(&self) -> crate::contracts::types::PlayStatisticsSnapshot {
        let mut snapshot = crate::contracts::types::PlayStatisticsSnapshot {
            generation: self.next_generation(),
            tracks: Vec::new(),
            playlists: Vec::new(),
            legacy_track_counts_imported: false,
        };
        let stats = self.play_statistics.lock().unwrap_or_else(|e| e.into_inner());
        snapshot.tracks = stats.track_plays.iter().map(|(track_id, plays)| crate::contracts::types::TrackPlayCount {
            track_id: track_id.clone(), plays: *plays,
        }).collect();
        snapshot.playlists = stats.playlist_plays.iter().map(|(playlist_id, plays)| crate::contracts::types::PlaylistPlayCount {
            playlist_id: playlist_id.clone(), plays: *plays,
        }).collect();
        snapshot.legacy_track_counts_imported = stats.legacy_track_counts_imported;
        snapshot
    }

    fn publish_play_statistics_snapshot(&self) {
        let snapshot = self.play_statistics_snapshot();
        self.publish(self.event(snapshot.generation, Event::PlayStatisticsSnapshot { snapshot }));
    }

    /// Count one successful audio start. This only touches memory: the
    /// durable write and the (whole-history) statistics event are coalesced by
    /// `flush_play_statistics`, so a skip never waits on 6 fsyncs.
    fn record_successful_track_start(&self, track_id: &TrackId, source_playlist_id: Option<&PlaylistId>) {
        let playlist_id = source_playlist_id.filter(|playlist_id| {
            // Inspect the library in place. Cloning the snapshot here copied
            // every track (and every metadata string) on each start.
            let library = self.library.lock().unwrap_or_else(|e| e.into_inner());
            library.playlists.iter().any(|playlist| {
                playlist.id == **playlist_id
                    && !playlist.name.eq_ignore_ascii_case("unsorted")
                    && playlist.ordered_track_ids.contains(track_id)
            })
        });
        let mut stats = self.play_statistics.lock().unwrap_or_else(|e| e.into_inner());
        stats.record_track(&track_id.0);
        if let Some(playlist_id) = playlist_id { stats.record_playlist(&playlist_id.0); }
        drop(stats);
        self.stats_dirty.store(true, Ordering::Release);
    }

    /// Ask the persistence pump for a timely save (pause, stop, queue clear).
    /// The request never performs I/O on the caller's thread.
    fn request_play_statistics_flush(&self) {
        self.stats_dirty.store(true, Ordering::Release);
        self.stats_flush_requested.store(true, Ordering::Release);
    }

    /// Persist and publish listening counts, coalesced to at most one write per
    /// `STATS_PERSIST_INTERVAL`. `force` skips the interval for boundaries that
    /// must be durable immediately (shutdown). Runs on the pump thread.
    fn flush_play_statistics(&self, force: bool) {
        if !self.stats_dirty.load(Ordering::Acquire) {
            return;
        }
        let now = std::time::Instant::now();
        {
            let mut last = self.stats_last_persist.lock().unwrap_or_else(|e| e.into_inner());
            if !force && now.duration_since(*last) < STATS_PERSIST_INTERVAL {
                return;
            }
            *last = now;
        }
        let home = self.settings_home.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let stats = self.play_statistics.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // Clear before writing: a start that lands during the write re-marks the
        // counts dirty and is picked up by the next flush.
        self.stats_dirty.store(false, Ordering::Release);
        if let Some(home) = home {
            if let Err(error) = stats.save(&home) {
                eprintln!("[luno-stats] could not persist listening counts: {error}");
                self.stats_dirty.store(true, Ordering::Release);
                self.publish(self.event(self.next_generation(), Event::Error { error: ContractError {
                    code: ErrorCode::Internal,
                    message: "Listening counts could not be saved and may not survive restart.".into(),
                    retryable: true,
                }}));
                return;
            }
        }
        // Publishing the whole-history snapshot is O(tracks + history) work
        // for the webview. A rapid skip burst must not pay it between clicks:
        // the durable save above still runs, and the counts reach the UI on the
        // first flush after the selection has been quiet for a few seconds (or
        // on an explicit/forced boundary such as shutdown).
        let settled = self
            .last_selection_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            >= std::time::Duration::from_secs(3);
        if force || settled {
            self.publish_play_statistics_snapshot();
        }
    }

    fn import_legacy_play_counts(&self, counts: &BTreeMap<String, u64>) -> Result<Value, ContractError> {
        let home = self.settings_home.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| ContractError {
            code: ErrorCode::Unavailable,
            message: "listening counts are unavailable until Luno finishes loading settings".into(),
            retryable: true,
        })?;
        let mut stats = self.play_statistics.lock().unwrap_or_else(|e| e.into_inner());
        if stats.legacy_track_counts_imported { return Ok(Value::Null); }
        let mut updated = stats.clone();
        updated.import_legacy_track_counts(counts);
        updated.save(&home).map_err(|_| ContractError {
            code: ErrorCode::Internal,
            message: "legacy listening counts could not be imported".into(),
            retryable: true,
        })?;
        *stats = updated;
        drop(stats);
        self.publish_play_statistics_snapshot();
        Ok(Value::Null)
    }

    /// Publishes a selected track while its asynchronous load is pending.
    /// Keep OS metadata aligned with the selection, but only emit TrackStarted
    /// after the output backend actually begins playing it.
    #[cfg(target_os = "macos")]
    fn publish_playback_pending(
        &self,
        snapshot: crate::contracts::types::PlaybackSnapshot,
        track: &TrackId,
    ) {
        let snapshot_generation = snapshot.generation;
        #[cfg(target_os = "macos")]
        self.publish_now_playing(&snapshot, Some(track));
        self.publish(self.event(snapshot_generation, Event::PlaybackSnapshot { snapshot }));
    }

    /// Publish truthful Now Playing metadata + playback state. Modern macOS
    /// consults `MPNowPlayingInfoCenter.playbackState` when deciding which
    /// process owns the hardware media keys; a launch-time claim without it
    /// silently loses routing back to other players.
    #[cfg(target_os = "macos")]
    fn publish_now_playing(
        &self,
        snapshot: &crate::contracts::types::PlaybackSnapshot,
        track: Option<&TrackId>,
    ) {
        if !self.media_keys_enabled.load(Ordering::Acquire) {
            crate::media_keys::clear_now_playing();
            return;
        }
        if let Some(track_id) = track {
            let metadata = self
                .library
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tracks
                .iter()
                .find(|track| &track.id == track_id)
                .map(|track| (track.title.clone(), track.artist.clone().unwrap_or_default(), track.album.clone().unwrap_or_default()));
            if let Some(metadata) = metadata {
                *self.now_playing_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(metadata);
            }
        }
        let (title, artist, album) = self
            .now_playing_track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        crate::media_keys::publish_now_playing(&crate::media_keys::NowPlaying {
            title,
            artist,
            album,
            duration_secs: snapshot.duration_ms.map(|ms| ms as f64 / 1000.0).unwrap_or(0.0),
            elapsed_secs: snapshot.position_ms as f64 / 1000.0,
            playing: snapshot.status == crate::contracts::types::PlaybackStatus::Playing,
        });
    }

    fn publish_queue_snapshot(&self) {
        #[cfg(target_os = "macos")]
        let (status, position, duration) = {
            let status = *self.playback_status.lock().unwrap_or_else(|e| e.into_inner());
            let (position, duration) = if matches!(status, crate::contracts::types::PlaybackStatus::Playing | crate::contracts::types::PlaybackStatus::Paused) {
                self.audio.lock().map(|backend| {
                    (backend.position().unwrap_or_default(), backend.duration().ok().flatten())
                }).unwrap_or_default()
            } else {
                (Duration::ZERO, None)
            };
            (status, position, duration)
        };
        #[cfg(not(target_os = "macos"))]
        let (status, position, duration) = (crate::contracts::types::PlaybackStatus::Stopped, Duration::ZERO, None);
        let snapshot = self.playback_snapshot(status, position, duration);
        self.publish_playback(snapshot, None);
    }

    fn queue_insert(&self, track_ids: Vec<TrackId>, next: bool) -> Result<Value, ContractError> {
        self.end_discover(true);
        if next { self.playback.lock().unwrap_or_else(|e| e.into_inner()).play_next(track_ids); }
        else { self.playback.lock().unwrap_or_else(|e| e.into_inner()).add_to_queue(track_ids); }
        self.sync_preview_physical_queue();
        self.publish_queue_snapshot();
        Ok(Value::Null)
    }

    fn physical_queue_edit_index(&self, index: usize) -> Result<usize, ContractError> {
        let discover = self.discover.lock().unwrap_or_else(|e| e.into_inner());
        match discover.as_ref().filter(|mode| mode.is_active()) {
            Some(mode) => mode.physical_index_for_projected(index).ok_or_else(|| ContractError::invalid("temporary recommendations cannot be edited in the queue")),
            None => Ok(index),
        }
    }

    fn sync_preview_physical_queue(&self) {
        let (queue, index) = {
            let playback = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            (playback.queue().to_vec(), playback.current_index())
        };
        if let Some(index) = index {
            let generation = {
                let mut preview = self.preview_session.lock().unwrap_or_else(|e| e.into_inner());
                preview.as_mut().filter(|session| session.is_active() && !session.is_prefetch())
                    .map(|session| { session.update_physical_queue(queue, index); session.generation() })
            };
            if let Some(generation) = generation { self.publish_preview_snapshot(generation); }
        }
    }

    fn queue_remove(&self, index: usize) -> Result<Value, ContractError> {
        let index = self.physical_queue_edit_index(index)?;
        self.end_discover(true);
        #[cfg(target_os = "macos")]
        let mut owner = self.playback_owner_lock();
        #[cfg(target_os = "macos")]
        let mut replacement_owner = None;
        let was_current = {
            let mut queue = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            let was_current = queue.current_index() == Some(index);
            #[cfg(target_os = "macos")]
            if was_current {
                replacement_owner = Some(Self::advance_playback_owner(&mut owner));
                self.tasks.cancel_key("playback-heartbeat");
            }
            if !queue.remove(index) {
                return Err(ContractError::invalid("queue index is out of range"));
            }
            was_current
        };
        if was_current { self.invalidate_preview_without_restore(); }
        else { self.sync_preview_physical_queue(); }
        // Removing the PLAYING row re-points current_index at the track that
        // shifted into its slot; without restarting audio the old track keeps
        // sounding while the published snapshot names a different one. Align
        // the output with the (new) current track, or stop when the queue emptied.
        #[cfg(target_os = "macos")]
        if was_current {
            let has_current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().is_some();
            if has_current {
                // Even if the replacement track cannot start, the removal must
                // still be published so the panel drops the removed row.
                return self.start_current_track_with_owner(replacement_owner.expect("current removal claimed a playback owner"))
                    .inspect_err(|_| self.publish_queue_snapshot());
            }
            if let Ok(mut backend) = self.audio.lock() {
                let _ = backend.stop();
            }
            if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                clock.stop();
            }
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) =
                crate::contracts::types::PlaybackStatus::Stopped;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = was_current;
        self.publish_queue_snapshot();
        Ok(Value::Null)
    }

    fn queue_reorder(&self, from: usize, to: usize) -> Result<Value, ContractError> {
        let from = self.physical_queue_edit_index(from)?;
        let to = self.physical_queue_edit_index(to)?;
        self.end_discover(true);
        if !self.playback.lock().unwrap_or_else(|e| e.into_inner()).reorder(from, to) {
            return Err(ContractError::invalid("queue index is out of range"));
        }
        self.sync_preview_physical_queue();
        self.publish_queue_snapshot();
        Ok(Value::Null)
    }

    #[cfg(target_os = "macos")]
    fn play_track(&self, track_id: TrackId) -> Result<Value, ContractError> {
        self.play_with_context(track_id.clone(), vec![track_id])
    }

    #[cfg(target_os = "macos")]
    fn play_with_context(&self, track_id: TrackId, context: Vec<TrackId>) -> Result<Value, ContractError> {
        self.play_with_context_from(track_id, context, None)
    }

    #[cfg(target_os = "macos")]
    fn play_from_playlist(&self, track_id: TrackId, context: Vec<TrackId>, playlist_id: PlaylistId) -> Result<Value, ContractError> {
        let library = self.library();
        let playlist = library.playlists.iter().find(|playlist| playlist.id == playlist_id).ok_or_else(|| ContractError {
            code: ErrorCode::NotFound,
            message: "playlist is no longer available".into(),
            retryable: false,
        })?;
        if playlist.name.eq_ignore_ascii_case("unsorted")
            || !playlist.ordered_track_ids.contains(&track_id)
            || context.is_empty()
            || !context.contains(&track_id)
            || context.iter().any(|id| !playlist.ordered_track_ids.contains(id))
        {
            return Err(ContractError::invalid("playback context is not from the selected playlist"));
        }
        self.play_with_context_from(track_id, context, Some(playlist_id))
    }

    #[cfg(target_os = "macos")]
    fn playback_owner_lock(&self) -> std::sync::MutexGuard<'_, u64> {
        self.playback_owner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a selection and report whether it belongs to a skip burst (a
    /// load is already touching storage, or the last selection was moments
    /// ago). Burst loads wait for quiet so abandoned skips never open files.
    #[cfg(target_os = "macos")]
    fn begin_selection(&self) -> bool {
        let now = std::time::Instant::now();
        let mut last = self.last_selection_at.lock().unwrap_or_else(|e| e.into_inner());
        let burst = self.audio_load_in_flight.load(Ordering::Acquire)
            || now.duration_since(*last) < SELECTION_BURST_WINDOW;
        *last = now;
        burst
    }

    /// Block until the newest selection has been quiet for `SELECTION_SETTLE`
    /// (or this task is superseded). Returns false when it must not load.
    #[cfg(target_os = "macos")]
    fn await_selection_quiet(&self, playback_owner: u64, token: &CancellationToken) -> bool {
        let deadline = std::time::Instant::now() + SELECTION_SETTLE_MAX;
        loop {
            if token.is_cancelled() || self.is_closing() {
                return false;
            }
            if *self.playback_owner.lock().unwrap_or_else(|e| e.into_inner()) != playback_owner {
                return false;
            }
            let quiet = self
                .last_selection_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .elapsed()
                >= SELECTION_SETTLE;
            if quiet || std::time::Instant::now() >= deadline {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(target_os = "macos")]
    fn advance_playback_owner(owner: &mut u64) -> u64 {
        *owner = owner.wrapping_add(1);
        if *owner == 0 { *owner = 1; }
        *owner
    }

    #[cfg(target_os = "macos")]
    fn play_with_context_from(&self, track_id: TrackId, context: Vec<TrackId>, source_playlist_id: Option<PlaylistId>) -> Result<Value, ContractError> {
        eprintln!("[luno-play] request {track_id:?} context_len={}", context.len());
        if context.is_empty() || !context.iter().any(|id| id == &track_id) {
            eprintln!("[luno-play] rejected: context must contain the selected track");
            return Err(ContractError::invalid("playback context must contain the selected track"));
        }
        // RESOLVE + HEAL THE WHOLE REQUEST UNDER ONE LOCK: a click that races
        // a rescan carries ids minted from the PREVIOUS snapshot, and when
        // duplicate-stem files let scan order decide which copy keeps the
        // plain id (vs `#<path-hash>`), EVERY entry can flip — not just the
        // clicked one. Healing ONLY the clicked track left the stored queue
        // full of dangling ids: auto-advance skipped, the queue panel and
        // Now Playing resolved nothing (the song the user just started
        // "disappeared"), and repeat clicks kept failing. Heal all of it:
        // effective track id, every context entry, then validate.
        let (track_id, context, path) = {
            let map = self.track_paths.lock().unwrap_or_else(|e| e.into_inner());
            let resolve = |id: &TrackId| -> Option<TrackId> {
                if map.contains_key(id) {
                    return Some(id.clone());
                }
                heal_track_id(&map, id).inspect(|healed| {
                    eprintln!("[luno-play] healed stale id {id:?} -> {healed:?}");
                })
            };
            let Some(effective) = resolve(&track_id).or_else(|| {
                self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|mode| mode.path_for(&track_id).map(|_| track_id.clone()))
            }) else {
                eprintln!("[luno-play] rejected: track not found locally: {track_id:?}");
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "track is not available locally".into(),
                    retryable: false,
                });
            };
            let mut healed_context: Vec<TrackId> = Vec::with_capacity(context.len());
            let mut seen = std::collections::HashSet::new();
            for id in context {
                if let Some(healed) = resolve(&id) {
                    if seen.insert(healed.0.clone()) {
                        healed_context.push(healed);
                    }
                }
            }
            if !healed_context.iter().any(|id| id == &effective) {
                healed_context.insert(0, effective.clone());
            }
            let Some(path) = map.get(&effective).cloned().or_else(|| {
                self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|mode| mode.path_for(&effective).cloned())
            }) else {
                eprintln!("[luno-play] rejected: healed track has no file: {effective:?}");
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "track is not available locally".into(),
                    retryable: false,
                });
            };
            (effective, healed_context, path)
        };
        eprintln!("[luno-play] resolved -> {} queue_len={}", path.display(), context.len());
        // A library selection is an explicit ownership transfer. Claim it
        // before tearing down temporary presentation so a heartbeat already
        // between ticks cannot advance or publish through the transition.
        let mut owner = self.playback_owner_lock();
        let playback_owner = Self::advance_playback_owner(&mut owner);
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        self.tasks.cancel_key("preview-heartbeat");
        if self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|session| session.is_active()) {
            let _ = self.leave_preview_for_library();
        }
        if self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|mode| mode.is_active()) {
            self.end_discover(false);
        }
        // The queue selection and the generation seen by a heartbeat are one
        // transition. A tick already past its sleep must either commit before
        // this click or observe the new owner and leave the selected queue
        // untouched.
        {
            let mut queue = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            queue.play_with_context(track_id.clone(), context);
            queue.set_source_playlist_id(source_playlist_id.clone());
        }
        // NOTE: video mode is NOT kicked here on purpose — `start_selected_track`
        // kicks it once the track actually starts playing (and auto-advance funnels
        // through the same path). Kicking in BOTH places spawned two prefetch passes
        // per switch (the second superseding the first mid-search), doubling yt-dlp
        // churn for zero benefit.
        // Acknowledge the selection immediately. Decoding runs on a runtime
        // task (`playback-load`) so the UI thread never blocks on audio
        // loading; a newer selection cancels the previous task by key.
        let ack = self.playback_snapshot(
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()),
            Duration::ZERO,
            None,
        );
        self.publish_playback_pending(ack.clone(), &track_id);
        let coalesce = self.begin_selection();
        let load_state = self.clone();
        let generation = ack.generation;
        self.submit(self.generation("playback-load", generation), move |token| {
            load_state.start_selected_track(track_id, path, source_playlist_id, playback_owner, coalesce, token);
        })
        .map_err(|_| ContractError {
            code: ErrorCode::Busy,
            message: "playback worker is unavailable".into(),
            retryable: true,
        })?;
        serde_json::to_value(ack).map_err(|e| ContractError {
            code: ErrorCode::Internal,
            message: e.to_string(),
            retryable: false,
        })
    }

    /// Decode and start a selected track on the runtime task thread. Decoding
    /// never holds the audio lock, so pause/seek/next commands stay responsive
    /// while a large file loads; a superseded request (cancelled token) stops
    /// decoding at the next packet and never starts playback.
    #[cfg(target_os = "macos")]
    fn start_selected_track(
        &self,
        track_id: TrackId,
        path: PathBuf,
        source_playlist_id: Option<PlaylistId>,
        playback_owner: u64,
        coalesce: bool,
        token: crate::runtime::task_registry::CancellationToken,
    ) {
        if token.is_cancelled() || self.is_closing()
            || *self.playback_owner.lock().unwrap_or_else(|e| e.into_inner()) != playback_owner
        {
            eprintln!("[luno-play] load cancelled for {track_id:?}");
            return;
        }
        let since_selection_at_entry = self
            .last_selection_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed();
        if coalesce && !self.await_selection_quiet(playback_owner, &token) {
            eprintln!("[luno-play] skipped storage for superseded selection {track_id:?}");
            return;
        }
        // Do not synchronously probe the file here. The streaming producer
        // already has to open the container, and the old duplicate pre-probe
        // was the entire multi-second first-click delay on cold/cloud files.
        // Use scan/provider duration when known; otherwise the producer fills
        // it after opening while the output stream is already live.
        let phase = std::time::Instant::now();
        let known_duration = self.library.lock().unwrap_or_else(|e| e.into_inner())
            .tracks.iter()
            .find(|track| track.id == track_id)
            .and_then(|track| track.duration_ms)
            .map(std::time::Duration::from_millis);
        let duration_lookup = phase.elapsed();
        if token.is_cancelled() || self.is_closing() {
            return;
        }
        struct LoadInFlight<'a>(&'a AtomicBool);
        impl Drop for LoadInFlight<'_> {
            fn drop(&mut self) { self.0.store(false, Ordering::Release); }
        }
        self.audio_load_in_flight.store(true, Ordering::Release);
        let _load_in_flight = LoadInFlight(&self.audio_load_in_flight);
        let phase = std::time::Instant::now();
        let info = {
            let mut backend = match self.audio.lock() {
                Ok(backend) => backend,
                Err(_) => {
                    eprintln!("[luno-play] audio lock poisoned");
                    return;
                }
            };
            // A worker may have been waiting for the backend mutex when a new
            // click superseded it. Recheck after acquiring the lock so it
            // cannot load or fail against the replacement selection.
            if token.is_cancelled() || self.is_closing() {
                return;
            }
            match backend.load_streaming_with_duration(&path, known_duration) {
                Ok(info) => info,
                Err(error) => {
                    drop(backend);
                    if token.is_cancelled() || self.is_closing() { return; }
                    eprintln!("[luno-play] load_streaming failed: {error:?}");
                    let _ = self.recover_from_backend_error_if_owner(error, playback_owner);
                    return;
                }
            }
        };
        let load_phase = phase.elapsed();
        if token.is_cancelled() || self.is_closing() {
            return;
        }
        // Claim the short start-and-publish transition. A newer selection can
        // proceed during decode, but it cannot be overwritten by a stale load
        // that finishes afterward.
        let mut owner = self.playback_owner_lock();
        if token.is_cancelled() || self.is_closing() || *owner != playback_owner {
            return;
        }
        let mut backend = match self.audio.lock() {
            Ok(backend) => backend,
            Err(_) => return,
        };
        if token.is_cancelled() {
            return;
        }
        let play_started = std::time::Instant::now();
        let play_result = backend.play();
        let play_phase = play_started.elapsed();
        if let Err(error) = play_result {
            drop(backend);
            eprintln!("[luno-play] backend.play failed: {error:?}");
            let recovery_owner = Self::advance_playback_owner(&mut owner);
            self.tasks.cancel_key("playback-heartbeat");
            self.recover_from_backend_error_with_owner(error, recovery_owner);
            return;
        }
        drop(backend);
        eprintln!("[luno-play] playing {track_id:?} ({}ms)", info.duration.map(|d| d.as_millis()).unwrap_or(0));
        self.playback.lock().unwrap_or_else(|e| e.into_inner()).record_started(track_id.clone(), false);
        self.record_recent(track_id.clone());
        *self.clock.lock().unwrap_or_else(|e| e.into_inner()) = Some(PlaybackClock::new(info.duration));
        if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.start(0.0); }
        *self.playback_stall.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.recovery.lock().unwrap_or_else(|e| e.into_inner()).record_success();
        *self.current_track.lock().unwrap_or_else(|e| e.into_inner()) = Some(track_id.clone());
        *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
        // Commit the audible identity before Discover publishes its restored
        // physical queue. Otherwise that queue snapshot combines the new
        // current index with the previous recommendation's audible ID, briefly
        // projecting stale recommendation metadata onto the player.
        self.discover_track_started(&track_id);
        let snapshot = self.playback_snapshot(
            crate::contracts::types::PlaybackStatus::Playing,
            Duration::ZERO,
            info.duration,
        );
        let publish_started = std::time::Instant::now();
        self.publish_playback(snapshot.clone(), Some(track_id.clone()));
        let publish_phase = publish_started.elapsed();
        let start_total = since_selection_at_entry + duration_lookup + load_phase + play_phase + publish_phase;
        if start_total > std::time::Duration::from_millis(100) {
            crate::diagnostics::record(&format!(
                "slow start: since_selection={since_selection_at_entry:?} duration_lookup={duration_lookup:?} load={load_phase:?} play={play_phase:?} publish={publish_phase:?} total={start_total:?}"
            ));
        }
        // Stage only after the audible identity has committed AND the state is
        // on the wire, and only once the selection has settled. Kicking on
        // every start made rapid skipping spawn a yt-dlp pass per skipped
        // track (21 process launches in one 2 s burst), saturating the machine
        // and parenting worker threads that outlived the selection.
        if self.video_mode_enabled() && self.video_surface_active.load(Ordering::Acquire) {
            self.schedule_video_pipeline_kick();
        }
        // Count the start only after the track is audibly playing and its
        // state is on the wire. Persistence is coalesced on the delivery pump,
        // so this never sits between the click and the UI update.
        self.record_successful_track_start(&track_id, source_playlist_id.as_ref());
        let heartbeat_state = self.clone();
        let generation = snapshot.generation;
        let heartbeat_track = track_id;
        let _ = self.submit(self.generation("playback-heartbeat", generation), move |token| {
            // One transient tick failure must NEVER kill the heartbeat: a dead
            // heartbeat froze every snapshot (scrubber, status, queue) until
            // restart, which read as "the app stopped responding".
            let mut consecutive_errors = 0u32;
            while !token.is_cancelled() && !heartbeat_state.is_closing() {
                std::thread::sleep(crate::playback::clock::HEARTBEAT);
                if token.is_cancelled() || heartbeat_state.is_closing() { break; }
                match heartbeat_state.heartbeat_tick(playback_owner, &heartbeat_track) {
                    Ok(true) => consecutive_errors = 0,
                    Ok(false) => break,
                    Err(error) => {
                        eprintln!("[luno-play] heartbeat tick failed: {error:?}");
                        consecutive_errors += 1;
                        if consecutive_errors >= 10 { break; }
                    }
                }
            }
        });
    }

    #[cfg(target_os = "macos")]
    /// Starts audio for the track ALREADY current in the queue WITHOUT
    /// touching queue structure. next/previous/auto-advance walk the existing
    /// (possibly shuffled) order; routing those through `play_with_context`
    /// made every skip RE-SHUFFLE the whole queue current-first under shuffle,
    /// which pinned previous() at index 0 ("can't go back a couple songs"),
    /// mutated the shuffle order on every press, and clobbered the original
    /// order so toggling shuffle off restored the shuffled sequence.
    #[cfg(target_os = "macos")]
    fn start_current_track(&self) -> Result<Value, ContractError> {
        let mut owner = self.playback_owner_lock();
        let playback_owner = Self::advance_playback_owner(&mut owner);
        self.start_current_track_with_owner(playback_owner)
    }

    #[cfg(target_os = "macos")]
    fn start_current_track_with_owner(&self, playback_owner: u64) -> Result<Value, ContractError> {
        // The old track's heartbeat must not keep publishing or attempt a
        // second advance while this selection loads asynchronously.
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        let (Some(track_id), source_playlist_id) = ({
            let queue = self.playback.lock().unwrap_or_else(|e| e.into_inner());
            (queue.current().cloned(), queue.source_playlist_id().cloned())
        }) else {
            return Ok(Value::Null);
        };
        if let Some(generation) = self.preview_session.lock().unwrap_or_else(|e| e.into_inner())
            .as_ref().filter(|session| session.is_active()).map(|session| session.generation()) {
            self.tasks.cancel_key(&format!("preview-audio-{generation}"));
        }
        // Same resolve+heal contract as play_with_context: a skip that races a
        // rescan must not resurrect the dangling-id family.
        let path = {
            let map = self.track_paths.lock().unwrap_or_else(|e| e.into_inner());
            match map.get(&track_id) {
                Some(path) => Some(path.clone()),
                None => heal_track_id(&map, &track_id).and_then(|healed| {
                    eprintln!("[luno-play] healed stale id {track_id:?} -> {healed:?}");
                    map.get(&healed).cloned()
                }).or_else(|| self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|mode| mode.path_for(&track_id).cloned())),
            }
        };
        let Some(path) = path else {
            // Discover mode projects recommendation ids before their asset is
            // staged. Selecting one prepares it and HOLDS playback on that
            // selection; the discover driver starts it once the asset lands.
            // Failing here instead fell back to a library track ("Next plays my
            // library").
            let discover_generation = self
                .discover
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|mode| mode.is_active() && mode.recommendations().contains(&track_id))
                .map(|mode| mode.generation());
            let Some(generation) = discover_generation else {
                eprintln!("[luno-play] rejected: track not found locally: {track_id:?}");
                return Err(ContractError {
                    code: ErrorCode::NotFound,
                    message: "track is not available locally".into(),
                    retryable: false,
                });
            };
            if let Ok(mut backend) = self.audio.lock() { let _ = backend.stop(); }
            self.tasks.cancel_key("playback-heartbeat");
            self.tasks.cancel_key("preview-heartbeat");
            if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.stop(); }
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Stopped;
            self.ensure_discover_prepared(generation, &track_id);
            let ack = self.playback_snapshot(
                crate::contracts::types::PlaybackStatus::Stopped,
                Duration::ZERO,
                None,
            );
            // No TrackStarted: the recommendation has not actually played yet,
            // so it must not enter recent history or count as a play.
            self.publish_playback(ack.clone(), None);
            return serde_json::to_value(ack).map_err(|e| ContractError {
                code: ErrorCode::Internal,
                message: e.to_string(),
                retryable: false,
            });
        };
        self.tasks.cancel_key("preview-heartbeat");
        let ack = self.playback_snapshot(
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()),
            Duration::ZERO,
            None,
        );
        self.publish_playback_pending(ack.clone(), &track_id);
        let coalesce = self.begin_selection();
        let load_state = self.clone();
        let generation = ack.generation;
        self.submit(self.generation("playback-load", generation), move |token| {
            load_state.start_selected_track(track_id, path, source_playlist_id, playback_owner, coalesce, token);
        })
        .map_err(|_| ContractError {
            code: ErrorCode::Busy,
            message: "playback worker is unavailable".into(),
            retryable: true,
        })?;
        serde_json::to_value(ack).map_err(|e| ContractError {
            code: ErrorCode::Internal,
            message: e.to_string(),
            retryable: false,
        })
    }

    #[cfg(target_os = "macos")]
    fn leave_preview_for_library(&self) -> Option<Handoff> {
        let generation = self.next_generation().0;
        let handoff = self
            .preview_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .filter(|session| session.is_active())
            .and_then(|session| {
                let focused = !session.is_prefetch();
                let handoff = session.invalidate(generation);
                // Prefetch never owns playback. Its captured queue may predate
                // shuffle or queue edits, so it must never be restored.
                focused.then_some(handoff)
            });
        self.cancel_preview_tasks();
        // Completed recommendation files belong to the active seed, not to
        // the focused presentation mode. Keep them available for replay,
        // discovery handoff, and Save; a new seed or shutdown owns cleanup.
        if handoff.is_some() {
            if let Ok(mut backend) = self.audio.lock() { let _ = backend.stop(); }
        }
        self.publish_preview_snapshot(generation);
        handoff
    }

    #[cfg(target_os = "macos")]
    fn next_track(&self) -> Result<Value, ContractError> {
        let mut owner = self.playback_owner_lock();
        let playback_owner = Self::advance_playback_owner(&mut owner);
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        self.next_track_with_owner(playback_owner)
    }

    #[cfg(target_os = "macos")]
    fn next_track_with_owner(&self, playback_owner: u64) -> Result<Value, ContractError> {
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        let handoff = if self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|session| session.is_active())
            && !self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|mode| mode.is_active())
        {
            self.leave_preview_for_library()
        } else { None };
        if let Some(handoff) = handoff {
            if let Some(index) = handoff.index {
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(handoff.queue, index);
            }
        }
        let advanced = self.playback.lock().unwrap_or_else(|e| e.into_inner()).next().cloned();
        if advanced.is_some() {
            self.start_current_track_with_owner(playback_owner)
        } else {
            // The queue is exhausted. An active Discover session hands the
            // block back: restore the captured queue at the seed position so
            // the library is intact when playback resumes.
            self.tasks.cancel_key("playback-heartbeat");
            self.end_discover(true);
            if let Ok(mut backend) = self.audio.lock() { backend.stop(); }
            if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.stop(); }
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Stopped;
            self.request_play_statistics_flush();
            self.publish_queue_snapshot();
            Ok(Value::Null)
        }
    }

    #[cfg(target_os = "macos")]
    fn previous_track(&self) -> Result<Value, ContractError> {
        let mut owner = self.playback_owner_lock();
        let playback_owner = Self::advance_playback_owner(&mut owner);
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        self.previous_track_with_owner(playback_owner)
    }

    #[cfg(target_os = "macos")]
    fn previous_track_with_owner(&self, playback_owner: u64) -> Result<Value, ContractError> {
        self.tasks.cancel_key("playback-heartbeat");
        self.tasks.cancel_key("playback-load");
        let handoff = if self.preview_session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|session| session.is_active())
            && !self.discover.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|mode| mode.is_active())
        {
            self.leave_preview_for_library()
        } else { None };
        if let Some(handoff) = handoff {
            if let Some(index) = handoff.index {
                self.playback.lock().unwrap_or_else(|e| e.into_inner()).project(handoff.queue, index);
            }
        }
        let went_back = self.playback.lock().unwrap_or_else(|e| e.into_inner()).previous().cloned();
        if went_back.is_some() {
            self.start_current_track_with_owner(playback_owner)
        } else {
            // At the start of the physical queue, Previous restores/restarts
            // the seed. Leaving a preview must never stop output silently.
            self.start_current_track_with_owner(playback_owner)
        }
    }

    #[cfg(target_os = "macos")]
    fn pause_track(&self) -> Result<Value, ContractError> {
        // Share the heartbeat/start commit boundary: a watchdog sampled before
        // this pause must finish first, never restart output after we pause it.
        let _owner = self.playback_owner_lock();
        if *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) == crate::contracts::types::PlaybackStatus::Paused {
            return Ok(Value::Null);
        }
        let mut backend = self.audio.lock().map_err(|_| ContractError {
            code: ErrorCode::Internal,
            message: "audio backend lock failed".into(),
            retryable: false,
        })?;
        backend.pause().map_err(Self::playback_error)?;
        // Publish the new status IMMEDIATELY: the heartbeat thread samples
        // playback_status + video_current independently, and if it ran between
        // "audio paused" and "status written" it saw (Playing, Paused) — which
        // its resume arm interprets as "audio restarted" — and flipped the
        // freshly-paused video back to Playing (2026-08-24).
        *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Paused;
        let position = match backend.position() {
            Ok(position) => position,
            Err(error) => { drop(backend); drop(_owner); self.recover_from_backend_error(error); return Ok(Value::Null); }
        };
        let duration = match backend.duration() {
            Ok(duration) => duration,
            Err(error) => { drop(backend); drop(_owner); self.recover_from_backend_error(error); return Ok(Value::Null); }
        };
        drop(backend);
        // Freeze/unfreeze the video in the SAME breath as the audio so the
        // user never sees a lag between pressing pause and the video stopping
        // (waiting for the 400ms heartbeat made the video feel detached).
        // The video_current lock MUST be scoped so it is RELEASED before
        // publish_video_state() runs — it re-acquires the same mutex, and a
        // publish under the held guard deadlocks the command thread (which
        // froze pause/resume and every later command; 2026-08-23).
        let mut video_followed = false;
        {
            let mut video_guard = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(video) = video_guard.as_mut() {
                if matches!(video.status, crate::contracts::events::VideoStatus::Playing | crate::contracts::events::VideoStatus::Ready) {
                    video.status = crate::contracts::events::VideoStatus::Paused;
                    video.position_ms = position.as_millis() as u64;
                    video_followed = true;
                }
            }
        }
        if video_followed {
            self.publish_video_state();
        }
        if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            clock.pause(0.0, Some(position));
        }
        self.request_play_statistics_flush();
        let snapshot = self.playback_snapshot(
            *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()),
            position,
            duration,
        );
        self.publish_playback(snapshot.clone(), None);
        serde_json::to_value(snapshot).map_err(|e| ContractError {
            code: ErrorCode::Internal,
            message: e.to_string(),
            retryable: false,
        })
    }

    /// Resumes a paused track WITHOUT reloading it — unlike `play_with_context`,
    /// which restarts from zero. A no-op when nothing is paused.
    #[cfg(target_os = "macos")]
    fn resume_track(&self) -> Result<Value, ContractError> {
        let _owner = self.playback_owner_lock();
        if *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) != crate::contracts::types::PlaybackStatus::Paused {
            return Ok(Value::Null);
        }
        // CATCH-UP KICK (2026-08-25): resuming after a long pause must find
        // the video ALREADY staged — "ready to go", not loading on resume. If
        // the current track's slot never resolved (dead Loading corpse,
        // missed kick, Unavailable retry), one idempotent pipeline pass runs
        // here, off the UI thread, before/while the audio resumes.
        if self.video_mode_enabled() && self.video_surface_active.load(Ordering::Acquire) {
            let current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
            if let Some(track) = current {
                if !self.current_video_live(&track) {
                    self.kick_video_pipeline();
                }
            }
        }
        let mut backend = self.audio.lock().map_err(|_| ContractError {
            code: ErrorCode::Internal,
            message: "audio backend lock failed".into(),
            retryable: false,
        })?;
        backend.play().map_err(Self::playback_error)?;
        let position = backend.position().unwrap_or_default();
        let duration = backend.duration().ok().flatten();
        drop(backend);
        // Resume the video in the same breath as the audio — the footer's
        // resume path goes through resume_track, which previously never
        // touched the video and left it frozen while the song played.
        let mut video_resumed = false;
        {
            let mut video_guard = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(video) = video_guard.as_mut() {
                if matches!(video.status, crate::contracts::events::VideoStatus::Paused) {
                    video.status = crate::contracts::events::VideoStatus::Playing;
                    video.position_ms = position.as_millis() as u64;
                    video_resumed = true;
                }
            }
        }
        // Publish OUTSIDE the guard: publish_video_state re-acquires the
        // same mutex — publishing under the held guard deadlocks (2026-08-23).
        if video_resumed {
            self.publish_video_state();
        }
        if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() { clock.resume(0.0); }
        *self.playback_status.lock().unwrap_or_else(|e| e.into_inner()) = crate::contracts::types::PlaybackStatus::Playing;
        let snapshot = self.playback_snapshot(
            crate::contracts::types::PlaybackStatus::Playing,
            position,
            duration,
        );
        self.publish_playback(snapshot.clone(), None);
        serde_json::to_value(snapshot).map_err(|e| ContractError {
            code: ErrorCode::Internal,
            message: e.to_string(),
            retryable: false,
        })
    }

    #[cfg(target_os = "macos")]
    fn seek_track(&self, position_ms: u64) -> Result<Value, ContractError> {
        let mut backend = self.audio.lock().map_err(|_| ContractError {
            code: ErrorCode::Internal,
            message: "audio backend lock failed".into(),
            retryable: false,
        })?;
        backend
            .seek(Duration::from_millis(position_ms))
            .map_err(Self::playback_error)?;
        let position = backend.position().map_err(Self::playback_error)?;
        let duration = backend.duration().map_err(Self::playback_error)?;
        if let Some(clock) = self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            clock.seek(position, 0.0);
        }
        // The video must land on the same page instantly: push the new audio
        // position into the video state and republish. The frontend clamps to
        // the staged video's duration and self-corrects residual drift.
        {
            let mut video_guard = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(video) = video_guard.as_mut() {
                if matches!(video.status, crate::contracts::events::VideoStatus::Playing | crate::contracts::events::VideoStatus::Paused) {
                    video.position_ms = position.as_millis() as u64;
                    drop(video_guard);
                    // Publish AFTER releasing video_current (deadlock rule).
                    self.publish_video_state();
                }
            }
        }
        let status = *self.playback_status.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = self.playback_snapshot(status, position, duration);
        self.publish_playback(snapshot.clone(), None);
        serde_json::to_value(snapshot).map_err(|e| ContractError {
            code: ErrorCode::Internal,
            message: e.to_string(),
            retryable: false,
        })
    }

    /// Maps a platform transport command to the engine's status-aware playback
    /// command. Pure, so the policy is testable without OS hooks.
    pub(crate) fn media_playback_command(
        command: crate::platform::media_session::MediaCommand,
        status: crate::contracts::types::PlaybackStatus,
        current: Option<TrackId>,
    ) -> Option<crate::contracts::events::Command> {
        use crate::contracts::{events::Command, types::PlaybackStatus};
        use crate::platform::media_session::MediaCommand;
        match command {
            MediaCommand::Toggle => match status {
                PlaybackStatus::Playing => Some(Command::Pause),
                PlaybackStatus::Paused => Some(Command::Resume),
                _ => current.map(|track_id| Command::Play { track_id }),
            },
            MediaCommand::Play => match status {
                PlaybackStatus::Playing => None,
                PlaybackStatus::Paused => Some(Command::Resume),
                _ => current.map(|track_id| Command::Play { track_id }),
            },
            MediaCommand::Pause => (status == PlaybackStatus::Playing).then_some(Command::Pause),
            MediaCommand::Next => Some(Command::Next),
            MediaCommand::Previous => Some(Command::Previous),
            // The engine pauses rather than unloads; Stop is the closest.
            MediaCommand::Stop => Some(Command::Pause),
        }
    }

    /// Platform-neutral transport handler used by SMTC/MPRIS and the macOS
    /// bridge. Honors the Settings ▸ media-keys switch.
    pub fn handle_media_command(&self, command: crate::platform::media_session::MediaCommand) {
        if !self.media_keys_enabled.load(Ordering::Acquire) {
            return;
        }
        let status = *self.playback_status.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.playback.lock().unwrap_or_else(|e| e.into_inner()).current().cloned();
        let Some(command) = Self::media_playback_command(command, status, current) else { return };
        static MEDIA_KEY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = MEDIA_KEY_SEQ.fetch_add(1, Ordering::Relaxed);
        let envelope = crate::contracts::events::CommandEnvelope {
            version: 1,
            request_id: format!("media-command-{}-{seq}", std::process::id()),
            command,
        };
        if let Err(error) = self.dispatch(envelope) {
            eprintln!("[luno-media] command dispatch failed: {error:?}");
        }
    }

    #[cfg(target_os = "macos")]
    pub fn handle_media_key(&self, key: crate::media_keys::MediaKey) {
        use crate::media_keys::MediaKey;
        use crate::platform::media_session::MediaCommand;
        let command = match key {
            MediaKey::Play => MediaCommand::Play,
            MediaKey::Pause => MediaCommand::Pause,
            MediaKey::Toggle => MediaCommand::Toggle,
            MediaKey::Next => MediaCommand::Next,
            MediaKey::Previous => MediaCommand::Previous,
        };
        self.handle_media_command(command);
    }

    #[cfg(target_os = "macos")]
    fn set_volume(&self, volume: f32) -> Result<Value, ContractError> {
        let volume = volume.clamp(0.0, 1.0);
        self.volume.store(volume.to_bits(), Ordering::Release);
        Ok(Value::Null)
    }

    #[cfg(target_os = "macos")]
    fn heartbeat_tick(&self, playback_owner: u64, track_id: &TrackId) -> Result<bool, ContractError> {
        // Sample the backend without the ownership lock. Loading a cold track
        // can hold the backend mutex for a while; queue clicks must remain free
        // to claim the next owner during that work.
        let sample = {
            let backend = self.audio.lock().map_err(|_| ContractError { code: ErrorCode::Internal, message: "audio backend lock failed".into(), retryable: false })?;
            backend.position().and_then(|position| {
                backend.duration().map(|duration| (position, duration, backend.is_finished()))
            })
        };
        let (position, duration, completion_state) = match sample {
            Ok(sample) => sample,
            Err(error) => {
                let mut owner = self.playback_owner_lock();
                if *owner != playback_owner { return Ok(false); }
                let recovery_owner = Self::advance_playback_owner(&mut owner);
                self.tasks.cancel_key("playback-heartbeat");
                self.recover_from_backend_error_with_owner(error, recovery_owner);
                return Err(ContractError { code: ErrorCode::Unavailable, message: "audio position or duration is unavailable".into(), retryable: true });
            }
        };
        // A heartbeat can finish its sleep just as a click replaces the queue.
        // The lock makes its commit atomic with that selection: it either
        // finishes first, or observes the new owner and cannot advance/publish.
        let mut owner = self.playback_owner_lock();
        if *owner != playback_owner
            || self.current_track.lock().unwrap_or_else(|e| e.into_inner()).as_ref() != Some(track_id)
        {
            return Ok(false);
        }
        let status = *self.playback_status.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = position;
        if status == crate::contracts::types::PlaybackStatus::Playing
            && completion_state == Some(true)
            && self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                .is_some_and(|clock| clock.dispatch_completion())
        {
            *self.playback_stall.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let next_owner = Self::advance_playback_owner(&mut owner);
            self.tasks.cancel_key("playback-heartbeat");
            self.next_track_with_owner(next_owner)?;
            return Ok(false);
        }
        // ---- Video follow: auto-play/pause + COARSE clock sync --------------
        // Event-driven, not poll-driven: publish ONLY on play/pause transitions
        // or a genuine >2s drift. Streaming an update every heartbeat tick made
        // the <video> micro-seek constantly (stop-start stutter) — between real
        // corrections the element plays freely in real time alongside the song.
        let elapsed_ms = elapsed.as_millis() as u64;
        let mut video_needs_publish = false;
        {
            let mut video = self.video_current.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = video.as_mut().filter(|state| state.track_id.as_ref() == Some(track_id)) {
                match (status, state.status) {
                    (crate::contracts::types::PlaybackStatus::Playing, crate::contracts::events::VideoStatus::Ready) => {
                        state.status = crate::contracts::events::VideoStatus::Playing;
                        state.position_ms = elapsed_ms;
                        video_needs_publish = true;
                    }
                    (crate::contracts::types::PlaybackStatus::Playing, crate::contracts::events::VideoStatus::Playing) => {
                        // Publish EVERY tick during normal playback so the UI
                        // always holds a fresh audio position for the video:
                        // scrubs must propagate and mode re-enables must mount
                        // at the true song position. The earlier stutter came
                        // from the frontend re-seeking on every stale update;
                        // VideoStage now ignores stale-by-arrival positions
                        // while actively playing and only acts on real drift.
                        state.position_ms = elapsed_ms;
                        video_needs_publish = true;
                    }
                    (crate::contracts::types::PlaybackStatus::Playing, crate::contracts::events::VideoStatus::Paused) => {
                        // Resume: audio restarted after a pause — follow it.
                        state.status = crate::contracts::events::VideoStatus::Playing;
                        state.position_ms = elapsed_ms;
                        video_needs_publish = true;
                    }
                    (_, crate::contracts::events::VideoStatus::Playing) => {
                        // Audio paused/stopped/died — the video must follow.
                        state.status = crate::contracts::events::VideoStatus::Paused;
                        video_needs_publish = true;
                    }
                    _ => {}
                }
            }
        }
        if video_needs_publish {
            self.publish_video_state();
        }
        // ----------------------------------------------------------------------
        // ---- Stall watchdog (mixer-idle completion parity) -------------------
        // While Playing, a healthy stream advances `position` every tick. A
        // silently-dead output stream freezes it. First: nudge the backend
        // (rebuilds a flagged stream). If it is STILL frozen one window later,
        // treat the track as finished and advance — exactly what the Tk
        // engine's mixer-idle detection did.
        enum StallAction { None, Rebuild, Advance }
        let stall_action = if status == crate::contracts::types::PlaybackStatus::Playing {
            const REBUILD_AFTER_TICKS: u32 = 10; // ~4 s frozen
            const ADVANCE_AFTER_TICKS: u32 = 20; // ~8 s frozen
            let mut stall = self.playback_stall.lock().unwrap_or_else(|e| e.into_inner());
            match *stall {
                Some((last, ticks)) if last == position => {
                    let next = ticks + 1;
                    let action = if next == REBUILD_AFTER_TICKS {
                        eprintln!("[luno-play] position stalled at {:?}; rebuilding output stream", position);
                        StallAction::Rebuild
                    } else if next >= ADVANCE_AFTER_TICKS {
                        eprintln!("[luno-play] still stalled after rebuild; advancing to next track");
                        StallAction::Advance
                    } else {
                        StallAction::None
                    };
                    // Reset on Advance so the NEXT track's load window cannot
                    // inherit this counter and trigger an immediate skip.
                    if matches!(action, StallAction::Advance) { *stall = None; }
                    else { *stall = Some((position, next)); }
                    action
                }
                _ => {
                    *stall = Some((position, 0));
                    StallAction::None
                }
            }
        } else {
            *self.playback_stall.lock().unwrap_or_else(|e| e.into_inner()) = None;
            StallAction::None
        };
        match stall_action {
            StallAction::Rebuild => {
                if let Ok(mut backend) = self.audio.lock() { let _ = backend.play(); }
            }
            StallAction::Advance => {
                let next_owner = Self::advance_playback_owner(&mut owner);
                self.tasks.cancel_key("playback-heartbeat");
                self.next_track_with_owner(next_owner)?;
                return Ok(false);
            }
            StallAction::None => {}
        }
        // ----------------------------------------------------------------------
        let due = completion_state.is_none()
            && self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                .is_some_and(|clock| clock.completion_due(elapsed, true, elapsed));
        if due && self.clock.lock().unwrap_or_else(|e| e.into_inner()).as_mut().is_some_and(|clock| clock.dispatch_completion()) {
            let next_owner = Self::advance_playback_owner(&mut owner);
            self.tasks.cancel_key("playback-heartbeat");
            self.next_track_with_owner(next_owner)?;
            return Ok(false);
        } else {
            let snapshot = self.playback_snapshot(status, position, duration);
            self.publish_playback(snapshot, None);
        }
        Ok(true)
    }

    pub fn shutdown_events(
        &self,
        reason: crate::contracts::events::ShutdownReason,
        deadline: Duration,
    ) -> ShutdownReport {
        let admission = self.admission.lock().unwrap_or_else(|e| e.into_inner());
        self.shutdown_events_locked(reason, deadline, &admission)
    }

    fn shutdown_events_locked(
        &self,
        reason: crate::contracts::events::ShutdownReason,
        deadline: Duration,
        _admission: &std::sync::MutexGuard<'_, ()>,
    ) -> ShutdownReport {
        let _responsive_admission = self.responsive_admission.write().unwrap_or_else(|e| e.into_inner());
        let mut stored_result = self.shutdown_result.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(report) = *stored_result {
            return report;
        }
        self.tasks.begin_shutdown();
        // Stop the optional persistent yt-dlp worker before helper processes
        // are reaped below, so its jobs do not outlive the session.
        crate::process::ytdlp_worker::shutdown();
        self.flush_play_statistics(true);
        #[cfg(target_os = "macos")]
        if let Ok(mut backend) = self.audio.lock() {
            backend.shutdown();
        }
        self.publish(self.event(
            Generation(0),
            Event::Shutdown {
                envelope: ShutdownEnvelope {
                    version: CONTRACT_VERSION,
                    state: ShutdownState::Requested,
                    reason,
                },
            },
        ));
        self.publish(self.event(
            Generation(0),
            Event::Shutdown {
                envelope: ShutdownEnvelope {
                    version: CONTRACT_VERSION,
                    state: ShutdownState::Draining,
                    reason,
                },
            },
        ));
        let started = std::time::Instant::now();
        let report = self.shutdown(deadline);
        let remaining = deadline.saturating_sub(started.elapsed());
        let process_ok = self.supervisor.shutdown(remaining);
        let remaining = deadline.saturating_sub(started.elapsed());
        let download_report = self.downloads.shutdown(remaining);
        let remaining = deadline.saturating_sub(started.elapsed());
        let pending_before_terminal = self.retry_event_delivery(remaining);
        let terminal_timed_out = report.timed_out
            || !process_ok
            || download_report.timed_out
            || pending_before_terminal > 0;
        let failed = report.failed;
        let state = if failed {
            ShutdownState::Failed
        } else if terminal_timed_out {
            ShutdownState::TimedOut
        } else {
            ShutdownState::Complete
        };
        self.publish(self.event(
            Generation(0),
            Event::Shutdown {
                envelope: ShutdownEnvelope {
                    version: CONTRACT_VERSION,
                    state,
                    reason,
                },
            },
        ));
        if failed {
            self.publish(self.event(
                Generation(0),
                Event::Error {
                    error: ContractError {
                        code: ErrorCode::Internal,
                        message: "shutdown failed because a worker panicked".into(),
                        retryable: false,
                    },
                },
            ));
        } else if terminal_timed_out {
            self.publish(self.event(
                Generation(0),
                Event::Error {
                    error: ContractError {
                        code: ErrorCode::Internal,
                        message: "shutdown timed out; workers remain active".into(),
                        retryable: false,
                    },
                },
            ));
        }
        let remaining = deadline.saturating_sub(started.elapsed());
        let undelivered = self.retry_event_delivery(remaining);
        // The terminal drain is the final authority for the shutdown report.
        let result = ShutdownReport {
            joined: report.joined,
            timed_out: !failed && (terminal_timed_out || undelivered > 0),
            failed,
            undelivered,
        };
        *stored_result = Some(result);
        result
    }

    fn retry_event_delivery(&self, deadline: Duration) -> usize {
        let started = std::time::Instant::now();
        loop {
            let pending = self.pending_events().len();
            let in_flight = *self.event_in_flight.lock().unwrap_or_else(|e| e.into_inner());
            let active = self.event_draining.load(Ordering::Acquire);
            let remaining_events = pending + in_flight.max(usize::from(active));
            let Some(sink) = self.event_sink.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
                return remaining_events;
            };
            let drained = self.drain_events(|event| sink(event.clone()));
            let pending = self.pending_events().len();
            let in_flight = *self.event_in_flight.lock().unwrap_or_else(|e| e.into_inner());
            let active = self.event_draining.load(Ordering::Acquire);
            let remaining = pending + in_flight.max(usize::from(active));
            if remaining == 0 && !matches!(drained, Ok(false)) {
                return 0;
            }
            if started.elapsed() >= deadline {
                return remaining;
            }
            std::thread::yield_now();
        }
    }

    pub fn run_process(
        &self,
        spec: crate::process::supervisor::ProcessSpec,
    ) -> Result<crate::process::supervisor::ProcessOutput, crate::process::supervisor::SuperviseError>
    {
        let _admission = self.admission.lock().unwrap_or_else(|e| e.into_inner());
        self.supervisor.run_admitted(spec, &self.tasks)
    }
    pub fn process_count(&self) -> usize {
        self.supervisor.registry.active_count()
    }
}

fn validate_home(home: &PathBuf) -> Result<(), ContractError> {
    if !home.is_absolute() || home.as_os_str().is_empty() || home.to_string_lossy().chars().any(char::is_control) || !home.is_dir() || std::fs::canonicalize(home).is_err() {
        return Err(ContractError::invalid("settings home must be an absolute safe directory"));
    }
    Ok(())
}

fn playlist_mutation_error(error: crate::library::mutations::MutationError) -> ContractError {
    use crate::library::mutations::MutationError;
    let code = match &error { MutationError::Io { .. } | MutationError::PartialCopy(_) => ErrorCode::Internal, MutationError::NotFound(_) => ErrorCode::NotFound, _ => ErrorCode::InvalidRequest };
    ContractError { code, message: error.to_string(), retryable: matches!(code, ErrorCode::Internal) }
}

fn safe_delete_response(result: crate::library::mutations::SafeDeleteResult, generation: Option<u64>) -> Value {
    serde_json::json!({
        "deleted": result.deleted,
        "needs_confirmation": result.needs_confirmation,
        "verification_incomplete": result.verification_incomplete,
        "final_copy_review_id": result.final_copy_review_id,
        "final_copies": result.final_copies,
        "generation": generation,
    })
}

fn validate_library_path(state: &AppState, path: &Path, allow_file: bool) -> Result<PathBuf, ContractError> {
    let root = state.scan_roots().first().cloned().ok_or_else(|| ContractError::invalid("no configured library root"))?;
    let root = std::fs::canonicalize(root).map_err(|_| ContractError { code: ErrorCode::NotFound, message: "configured library root is unavailable".into(), retryable: false })?;
    if !path.is_absolute() || path.to_string_lossy().chars().any(char::is_control) { return Err(ContractError::invalid("path must be absolute and safe")); }
    let candidate = if path.exists() { std::fs::canonicalize(path) } else { path.parent().map(std::fs::canonicalize).unwrap_or_else(|| Err(std::io::Error::other("missing parent"))) };
    let candidate = candidate.map_err(|_| ContractError::invalid("path is unavailable"))?;
    if !candidate.starts_with(&root) || (!allow_file && !path.is_dir()) { return Err(ContractError::invalid("path is outside the configured library")); }
    Ok(candidate)
}

/// Sanitize a user-supplied artist/title component into a safe filename stem.
/// Mirrors the frontend download sanitizer so an edited name and a downloaded
/// name are treated identically by the scanner.
fn sanitize_track_stem(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() && !"<>:\"/\\|?*".contains(*character))
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .trim()
        .to_owned()
}

fn sanitize_download_error(error: &str) -> String {
    // Never echo arbitrary helper stderr: it may contain paths, signed media
    // URLs, browser diagnostics, or credentials. Classify the complete message
    // so an earlier warning cannot hide the actual provider failure.
    let reason = error.to_ascii_lowercase();
    let message = if reason.contains("already exists") || reason.starts_with("collision(") {
        "A file already exists at this destination. Choose a different name or destination."
    } else if reason.contains("http error 403") || reason.contains("http 403") {
        "YouTube refused the audio download (HTTP 403). Retry later or choose another source video."
    } else if reason.contains("sign in") || reason.contains("sign-in") || reason.contains("login required") || reason.contains("private video") || reason.contains("age-restricted") || reason.contains("members-only") {
        "This video requires account access or is restricted. Choose a publicly playable source video."
    } else if reason.contains("video unavailable") || reason.contains("video is unavailable") || reason.contains("removed") || reason.contains("copyright") || reason.contains("not available in your country") || reason.contains("http error 404") {
        "This source video is unavailable. Choose another source video."
    } else if reason.contains("no video results") || reason.contains("no results") || reason.contains("no matching") {
        "No matching video was found. Try a different artist/title search or a direct video URL."
    } else if reason.contains("requested format") || reason.contains("no video formats") || reason.contains("only images") {
        "No downloadable audio format is available for this video. Choose another source video."
    } else if reason.contains("http error 429") || reason.contains("too many requests") {
        "The provider is limiting download requests (HTTP 429). Wait a few minutes before retrying."
    } else if reason.contains("timed out") || reason.contains("timeout") || reason.contains("unable to resolve") || reason.contains("name resolution") || reason.contains("network is unreachable") || reason.contains("connection refused") || reason.contains("connection reset") {
        "The download could not reach the provider. Check your connection and retry."
    } else if reason.contains("permission denied") || reason.contains("writable") {
        "Cannot save downloaded audio: permission denied. Choose a writable destination."
    } else if reason.contains("no space left") || reason.contains("disk is full") {
        "Cannot save downloaded audio: disk is full. Free some disk space and retry."
    } else if reason.contains("ffmpeg") || reason.contains("ffprobe") || reason.contains("postprocess") || reason.contains("conversion failed") {
        "Audio conversion failed. Retry the download or choose another source video."
    } else if reason.contains("validated") || reason.contains("invalidoutput") || reason.contains("output is empty") || reason.contains("recognized media") {
        "Downloaded audio could not be validated. Retry the download or choose another source video."
    } else if reason.contains("cannot save downloaded audio") || reason.contains("could not record success marker") || reason.contains("unresolved state could not be saved") || reason.contains("retry could not be recorded") {
        "Cannot save download data. Check that the library is available and writable, then retry."
    } else if reason.contains("cancelled") {
        "Download cancelled."
    } else if reason.contains("helper could not start") || reason.contains("helper exited") || reason.contains("helper wait failed") {
        "The download helper failed to run. Restart Luno and retry the download."
    } else {
        "The download failed. Retry or choose another source video."
    };
    message.into()
}

#[cfg(all(test, target_os = "macos"))]
mod transport_regression_tests {
    use super::*;
    use crate::contracts::types::PlaybackSnapshot;

    fn wait_for_current_track(state: &AppState, track_id: &TrackId) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            let current = state.current_track.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let playing = *state.playback_status.lock().unwrap_or_else(|e| e.into_inner()) == crate::contracts::types::PlaybackStatus::Playing;
            if current.as_ref() == Some(track_id) && playing { return; }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {track_id:?} to start");
    }

    fn envelope(request_id: &str, command: Command) -> CommandEnvelope {
        CommandEnvelope { version: CONTRACT_VERSION, request_id: request_id.into(), command }
    }

    /// Regression for the 2026-11-21 report that EVERY Next in All Music took
    /// 1-3 s after rebuilding: a background Discover fetch held the serial
    /// admission mutex, and transport commands were classified as
    /// non-responsive, so each click queued behind the network call. Transport
    /// (and Discover itself) must run on the lifecycle read guard.
    #[test]
    fn transport_does_not_wait_for_the_serial_admission() {
        let state = AppState::new(8);
        let held = state.admission.lock().unwrap_or_else(|e| e.into_inner());
        let runner = state.clone();
        let (release, waiting) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for command in [
                Command::Next,
                Command::Previous,
                Command::Pause,
                Command::Resume,
                Command::Seek { position_ms: 0 },
                Command::ToggleShuffle,
                Command::Discover { artist: "Artist".into(), title: "Title".into(), limit: 1 },
            ] {
                let _ = runner.dispatch(CommandEnvelope { version: CONTRACT_VERSION, request_id: format!("responsive-{command:?}"), command });
            }
            let _ = release.send(());
        });
        assert!(
            waiting.recv_timeout(Duration::from_secs(2)).is_ok(),
            "transport/Discover must not queue behind the serial admission"
        );
        drop(held);
    }

    /// Selecting another song from the SAME context must not re-ship the
    /// queue. It used to bump the revision, so every row click put 4 298 ids
    /// (~250 KB) in both the acknowledgement and the event; the webview fell
    /// behind and random song picks took up to three seconds.
    #[test]
    #[cfg(target_os = "macos")]
    fn repeated_selection_in_the_same_context_returns_a_small_ack() {
        let home = std::env::temp_dir().join(format!("luno-same-context-ack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let state = AppState::new(8);
        let tracks: Vec<TrackId> = (0..64).map(|index| TrackId::new(format!("metadata:same{index}:0")).unwrap()).collect();
        for track in &tracks {
            let path = home.join(format!("{}.wav", track.0.replace(':', "_")));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap_or_else(|e| e.into_inner()).insert(track.clone(), path);
        }

        let first = state.play_with_context_from(tracks[0].clone(), tracks.clone(), None).expect("first selection");
        let first_size = first.to_string().len();
        assert!(first["queue"].is_array(), "the first selection establishes the queue");
        assert!(first_size > 1000, "the first ack carries the queue, got {first_size} bytes");
        let revision = state.playback.lock().unwrap_or_else(|e| e.into_inner()).revision();

        let second = state.play_with_context_from(tracks[5].clone(), tracks.clone(), None).expect("second selection");
        assert!(second["queue"].is_null(), "same-context selection must not re-ship the queue");
        assert!(second.to_string().len() < 1024, "ack stays O(1), got {} bytes", second.to_string().len());
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).revision(), revision, "no revision bump for a position move");
        assert_eq!(state.playback.lock().unwrap_or_else(|e| e.into_inner()).current(), Some(&tracks[5]));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Regression for the 2026-11-20 "it took ~3 s for the next song" report:
    /// the reported machine has `video_mode: true`. Every track start used to
    /// kick the video pipeline, so hammering Next launched a yt-dlp pass per
    /// skipped track (11 process launches during 2 s of skipping, 21 in a
    /// 6-skip burst) and cloned the whole library on each start. A skip burst
    /// must launch NO video lookups; the settled track still stages.
    #[test]
    #[cfg(unix)]
    fn rapid_skips_launch_no_video_lookups() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("luno-video-spam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let video_root = root.join("videos");
        let music = root.join("library");
        let helper = root.join("fake-yt-dlp");
        let log = root.join("yt-dlp.log");
        std::fs::create_dir_all(music.join("Unsorted")).unwrap();
        std::fs::write(&helper, format!(r#"#!/bin/sh
echo "$*" >> "{}"
case " $* " in
  *" --dump-json "*)
    printf '{{"id":"vid","title":"%s","uploader":"Artist","webpage_url":"https://www.youtube.com/watch?v=vid"}}\n' "$*"
    ;;
  *)
    output=''
    previous=''
    for argument in "$@"; do
      if [ "$previous" = 'output' ]; then output="$argument"; fi
      if [ "$argument" = '-o' ]; then previous='output'; else previous=''; fi
    done
    printf 'synthetic mp4 bytes' > "$output"
    ;;
esac
"#, log.display())).unwrap();
        let mut permissions = std::fs::metadata(&helper).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&helper, permissions).unwrap();

        let state = AppState::new(32);
        state.set_video_runtime(video_root, Some(helper), None);
        let mut paths = Vec::new();
        for index in 0..40u32 {
            let path = music.join(format!("Unsorted/Spam Artist - Track {index}.wav"));
            std::fs::write(&path, b"fixture").unwrap();
            paths.push(path);
        }
        let snapshot = state.replace_library(Generation(1), BTreeMap::from([("Unsorted".to_string(), paths)]));
        let ids: Vec<TrackId> = snapshot.tracks.iter().map(|track| track.id.clone()).collect();
        *state.video_mode_enabled.lock().unwrap_or_else(|e| e.into_inner()) = true;
        state.play_with_context_from(ids[0].clone(), ids.clone(), None).unwrap();
        wait_for_current_track(&state, &ids[0]);
        state.tasks.cancel_key("playback-heartbeat");
        // Let the first track's own (settled) staging pass finish, then start
        // counting from a clean slate.
        let settle_deadline = std::time::Instant::now() + Duration::from_secs(6);
        while *state.video_prefetch_running.lock().unwrap_or_else(|e| e.into_inner())
            && std::time::Instant::now() < settle_deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_file(&log);
        let invocations = || std::fs::read_to_string(&log).map(|text| text.lines().count()).unwrap_or(0);

        let mut slowest = Duration::ZERO;
        for index in 1..=20 {
            let start = std::time::Instant::now();
            state.dispatch(envelope(&format!("video-spam-{index}"), Command::Next)).unwrap();
            let target = state.playback.lock().unwrap().current().cloned().unwrap();
            wait_for_current_track(&state, &target);
            slowest = slowest.max(start.elapsed());
            std::thread::sleep(Duration::from_millis(60));
        }
        let during = invocations();
        assert_eq!(during, 0, "a skip burst must not launch video lookups, saw {during}");
        assert!(
            slowest < Duration::from_millis(250),
            "skips with video mode enabled must stay immediate, slowest {slowest:?}"
        );
        assert!(
            state.tasks.active_count() <= 12,
            "a skip burst must not pile up video workers, active={}",
            state.tasks.active_count()
        );

        // Browsing the library never stages: give any stray pass time to show
        // up, then open the song page and require the settled track to stage.
        std::thread::sleep(Duration::from_millis(1500));
        assert!(
            invocations() == 0,
            "a hidden video surface must never stage, saw {} lookups",
            invocations()
        );
        state
            .dispatch(envelope("open-song-page", Command::SetVideoSurface { visible: true }))
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let current = state.playback.lock().unwrap().current().cloned().unwrap();
        let mut ready = false;
        while std::time::Instant::now() < deadline {
            if invocations() > 0 {
                ready = state.video_current.lock().unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_some_and(|video| video.track_id.as_ref() == Some(&current) && video.staged_path.is_some());
                if ready {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(ready, "the settled track must still stage its video after the burst");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Backend stub with slow storage: every load blocks like a cold/iCloud
    /// file open and records which files the app actually touched.
    #[derive(Clone)]
    struct SlowLoadProbe(StdArc<Mutex<SlowLoadState>>);

    #[derive(Default)]
    struct SlowLoadState {
        loads: Vec<PathBuf>,
        current_path: Option<PathBuf>,
        load_ms: u64,
    }

    impl SlowLoadProbe {
        fn new(load_ms: u64) -> Self {
            Self(StdArc::new(Mutex::new(SlowLoadState { load_ms, ..Default::default() })))
        }
        fn loads(&self) -> Vec<PathBuf> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).loads.clone()
        }
    }

    impl AudioBackend for SlowLoadProbe {
        fn load(&mut self, path: &Path) -> Result<crate::playback::backend::TrackInfo, BackendError> {
            self.load_streaming(path)
        }
        fn load_streaming(&mut self, path: &Path) -> Result<crate::playback::backend::TrackInfo, BackendError> {
            self.load_streaming_with_duration(path, None)
        }
        fn load_streaming_with_duration(
            &mut self,
            path: &Path,
            known_duration: Option<Duration>,
        ) -> Result<crate::playback::backend::TrackInfo, BackendError> {
            let load_ms = self.0.lock().unwrap_or_else(|e| e.into_inner()).load_ms;
            std::thread::sleep(Duration::from_millis(load_ms));
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.loads.push(path.to_path_buf());
            state.current_path = Some(path.to_path_buf());
            Ok(crate::playback::backend::TrackInfo {
                path: path.to_path_buf(),
                duration: known_duration.or(Some(Duration::from_secs(120))),
                format: crate::playback::backend::OutputFormat::default(),
            })
        }
        fn play(&mut self) -> Result<(), BackendError> { Ok(()) }
        fn pause(&mut self) -> Result<(), BackendError> { Ok(()) }
        fn seek(&mut self, _position: Duration) -> Result<(), BackendError> { Ok(()) }
        fn position(&self) -> Result<Duration, BackendError> { Ok(Duration::ZERO) }
        fn duration(&self) -> Result<Option<Duration>, BackendError> { Ok(Some(Duration::from_secs(120))) }
        fn is_finished(&self) -> Option<bool> { Some(false) }
    }

    /// Regression for "two rapid Nexts while a song is loading took ~3 s":
    /// every superseded selection used to run its own file open, and those
    /// opens serialize on the audio backend, so the wanted track queued behind
    /// abandoned storage reads. A burst must open storage for the settled
    /// track only, and a single skip must stay immediate.
    #[test]
    fn rapid_skips_during_a_load_do_not_queue_abandoned_storage_reads() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let home = std::env::temp_dir().join(format!("luno-slowload-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let state = AppState::new(16);
        let tracks: Vec<TrackId> = (0..20).map(|i| TrackId::new(format!("metadata:slow {i}:0")).unwrap()).collect();
        for id in &tracks {
            let path = home.join(format!("{}.m4a", id.0.replace(':', "_").replace(' ', "_")));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap().insert(id.clone(), path);
        }
        let probe = SlowLoadProbe::new(150);
        *state.audio.lock().unwrap() = Box::new(probe.clone());
        state.play_with_context_from(tracks[0].clone(), tracks.clone(), None).unwrap();
        wait_for_current_track(&state, &tracks[0]);
        state.tasks.cancel_key("playback-heartbeat");
        std::thread::sleep(Duration::from_millis(400));

        // A single skip from idle must not wait for a settle window.
        let idle_start = std::time::Instant::now();
        state.dispatch(envelope("slow-single", Command::Next)).unwrap();
        let single_target = state.playback.lock().unwrap().current().cloned().unwrap();
        wait_for_current_track(&state, &single_target);
        assert!(
            idle_start.elapsed() < Duration::from_millis(450),
            "a single skip must load immediately, took {:?}",
            idle_start.elapsed()
        );
        std::thread::sleep(Duration::from_millis(400));
        probe.0.lock().unwrap_or_else(|e| e.into_inner()).loads.clear();

        // Click Next once, then four more times while that load is in flight.
        state.dispatch(envelope("slow-burst-0", Command::Next)).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        for index in 1..=4 {
            std::thread::sleep(Duration::from_millis(10));
            state.dispatch(envelope(&format!("slow-burst-{index}"), Command::Next)).unwrap();
        }
        let target = state.playback.lock().unwrap().current().cloned().unwrap();
        let burst_start = std::time::Instant::now();
        wait_for_current_track(&state, &target);
        let elapsed = burst_start.elapsed();
        let loads = probe.loads();
        assert!(
            loads.len() <= 2,
            "only the in-flight and settled tracks may touch storage, opened {} files: {loads:?}",
            loads.len()
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "the settled track must start promptly, took {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Regression for the 2026-11-20 spam report: every track start used to
    /// rewrite the whole listening-counts file (26-62 ms of fsyncs, writer-lock
    /// contention under spam) *before* the new track's state reached the UI.
    /// Starts must only mark counts dirty; persistence is coalesced off-path.
    #[test]
    fn rapid_starts_do_not_write_listening_counts_per_skip() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let home = std::env::temp_dir().join(format!("luno-stats-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".luno_config.json"), "{\"music_root\": \"/tmp\"}").unwrap();
        let state = AppState::new(16);
        let tracks: Vec<TrackId> = (0..30).map(|i| TrackId::new(format!("metadata:stats {i}:0")).unwrap()).collect();
        for id in &tracks {
            let path = home.join(format!("{}.m4a", id.0.replace(':', "_").replace(' ', "_")));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap().insert(id.clone(), path);
        }
        state.dispatch(envelope("stats-settings", Command::LoadSettings { home: home.display().to_string() })).unwrap();
        state.play_with_context_from(tracks[0].clone(), tracks.clone(), None).unwrap();
        wait_for_current_track(&state, &tracks[0]);
        state.tasks.cancel_key("playback-heartbeat");
        let stats_file = home.join(".luno_play_statistics.json");
        let starts_before = state.play_statistics_snapshot().tracks.len();
        let count_stats_events = |state: &AppState| {
            state
                .events()
                .into_iter()
                .filter(|event| matches!(event.event, Event::PlayStatisticsSnapshot { .. }))
                .count()
        };
        let stats_events_before = count_stats_events(&state);

        for index in 1..=15 {
            state.dispatch(envelope(&format!("stats-next-{index}"), Command::Next)).unwrap();
            let expected = state.playback.lock().unwrap().current().cloned().expect("selection");
            wait_for_current_track(&state, &expected);
        }

        assert!(
            !stats_file.exists(),
            "no per-skip durable write may happen on the start path"
        );
        assert_eq!(
            count_stats_events(&state),
            stats_events_before,
            "no whole-history statistics event per start"
        );

        // A boundary flush persists everything and publishes exactly one event.
        state.flush_play_statistics(true);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&stats_file).expect("counts persisted on flush")).unwrap();
        let plays = saved["track_plays"].as_object().expect("track plays map");
        assert!(
            plays.len() > starts_before,
            "the boundary flush must persist the starts: {plays:?}"
        );
        assert_eq!(
            count_stats_events(&state),
            stats_events_before + 1,
            "one statistics publication per flush"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Durable counts still land without the transport path: the delivery pump
    /// owns the coalesced write.
    #[test]
    fn listening_counts_persist_through_the_delivery_pump() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let home = std::env::temp_dir().join(format!("luno-stats-pump-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".luno_config.json"), "{\"music_root\": \"/tmp\"}").unwrap();
        let state = AppState::new(16);
        let track = TrackId::new("metadata:pump artist - pump song:0").unwrap();
        let path = home.join("song.m4a");
        std::fs::write(&path, b"fixture").unwrap();
        state.track_paths.lock().unwrap().insert(track.clone(), path);
        state.set_event_sink(StdArc::new(|_| Ok(())));
        state
            .dispatch(envelope("pump-settings", Command::LoadSettings { home: home.display().to_string() }))
            .unwrap();
        state.play_with_context_from(track.clone(), vec![track.clone()], None).unwrap();
        wait_for_current_track(&state, &track);
        state.start_event_delivery_pump();

        let stats_file = home.join(".luno_play_statistics.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !stats_file.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&stats_file).expect("pump persisted counts")).unwrap();
        assert!(
            saved["track_plays"].get(track.0.as_str()).is_some(),
            "the started track must be counted: {saved:?}"
        );
        state.stop_event_delivery();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A consumer that falls behind must receive the newest state, not replay a
    /// long stale backlog (the "spam until it lags by seconds" failure mode).
    #[test]
    fn a_slow_consumer_gets_the_newest_state_instead_of_a_stale_backlog() {
        let state = AppState::new(1);
        for generation in 1..=20u64 {
            state.publish(state.event(
                Generation(generation),
                Event::PlaybackSnapshot {
                    snapshot: crate::contracts::types::PlaybackSnapshot {
                        queue: None,
                        current_index: Some(0),
                        audible_track_id: None,
                        shuffle: false,
                        repeat: ContractRepeatMode::Off,
                        position_ms: generation,
                        duration_ms: Some(180_000),
                        status: crate::contracts::types::PlaybackStatus::Playing,
                        generation: Generation(generation),
                    },
                },
            ));
        }
        assert_eq!(state.pending_events().len(), 20);
        let delivered = StdArc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        state
            .drain_events(move |event| {
                if let Event::PlaybackSnapshot { snapshot } = &event.event {
                    sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(snapshot.position_ms);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(
            *delivered.lock().unwrap_or_else(|e| e.into_inner()),
            vec![20],
            "superseded snapshots are dropped, the newest state is delivered"
        );

        // A queue-carrying snapshot survives coalescing even when later
        // position-only ticks supersede it; otherwise the client never learns
        // the new queue.
        let state = AppState::new(1);
        let publish_snapshot = |position_ms: u64, queue: Option<Vec<TrackId>>, generation: u64| {
            state.publish(state.event(
                Generation(generation),
                Event::PlaybackSnapshot {
                    snapshot: crate::contracts::types::PlaybackSnapshot {
                        queue,
                        current_index: Some(0),
                        audible_track_id: None,
                        shuffle: false,
                        repeat: ContractRepeatMode::Off,
                        position_ms,
                        duration_ms: Some(180_000),
                        status: crate::contracts::types::PlaybackStatus::Playing,
                        generation: Generation(generation),
                    },
                },
            ));
        };
        publish_snapshot(1, Some(vec![TrackId("queue".into())]), 1);
        for generation in 2..=20u64 {
            publish_snapshot(generation, None, generation);
        }
        let seen: StdArc<Mutex<Vec<(u64, bool)>>> = StdArc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        state
            .drain_events(move |event| {
                if let Event::PlaybackSnapshot { snapshot } = &event.event {
                    sink_seen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((snapshot.position_ms, snapshot.queue.is_some()));
                }
                Ok(())
            })
            .unwrap();
        let seen = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert!(
            seen.iter().any(|(_, carried)| *carried),
            "the queue-carrying snapshot must survive coalescing: {seen:?}"
        );
        assert_eq!(seen.last().map(|(position, _)| *position), Some(20), "newest state is last: {seen:?}");
    }

    /// A webview that reloads keeps the backend running but has seen no
    /// playback state. The next replay must restore the full queue even when
    /// no heartbeat is running (stopped/paused player).
    #[test]
    fn a_reattached_webview_receives_the_queue_again() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let home = std::env::temp_dir().join(format!("luno-reattach-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let state = AppState::new(16);
        let tracks: Vec<TrackId> = (0..100).map(|i| TrackId::new(format!("metadata:reattach {i}:0")).unwrap()).collect();
        for id in &tracks {
            let path = home.join(format!("{}.m4a", id.0.replace(':', "_").replace(' ', "_")));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap().insert(id.clone(), path);
        }
        let delivered: StdArc<Mutex<Vec<PlaybackSnapshot>>> = StdArc::new(Mutex::new(Vec::new()));
        let sink_delivered = delivered.clone();
        state.set_event_sink(StdArc::new(move |event| {
            if let Event::PlaybackSnapshot { snapshot } = &event.event {
                sink_delivered.lock().unwrap_or_else(|e| e.into_inner()).push(snapshot.clone());
            }
            Ok(())
        }));
        state.start_event_delivery_pump();
        state.play_with_context_from(tracks[0].clone(), tracks.clone(), None).unwrap();
        wait_for_current_track(&state, &tracks[0]);
        state.tasks.cancel_key("playback-heartbeat");
        std::thread::sleep(Duration::from_millis(500));
        state.dispatch(envelope("reattach-pause", Command::Pause)).unwrap();
        assert!(
            delivered.lock().unwrap_or_else(|e| e.into_inner()).last().is_some_and(|snapshot| snapshot.queue.is_none()),
            "pause after the queue publication must not repeat it"
        );

        state.replay_latest();
        let replayed = delivered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
            .expect("replay must publish playback state");
        assert_eq!(
            replayed.queue.as_deref(),
            Some(tracks.as_slice()),
            "a reattached webview must receive the authoritative queue again"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Regression for the 2026-11-20 lag report: every pause, skip, and
    /// 400 ms heartbeat used to re-serialize the whole playback queue. At a
    /// 2000-track context that is ~60 KiB per event twice per action, and the
    /// webview pays for it on the UI thread. Only a real queue change may
    /// carry the array now.
    #[test]
    fn transport_and_heartbeat_snapshots_omit_an_unchanged_queue() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let home = std::env::temp_dir().join(format!("luno-payload-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let state = AppState::new(16);
        let tracks: Vec<TrackId> = (0..2000).map(|i| TrackId::new(format!("metadata:payload {i}:0")).unwrap()).collect();
        for id in &tracks {
            let path = home.join(format!("{}.m4a", id.0.replace(':', "_").replace(' ', "_")));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap().insert(id.clone(), path);
        }
        state.play_with_context_from(tracks[0].clone(), tracks.clone(), None).unwrap();
        wait_for_current_track(&state, &tracks[0]);
        state.tasks.cancel_key("playback-heartbeat");
        std::thread::sleep(Duration::from_millis(500));

        let published = |state: &AppState| -> Vec<PlaybackSnapshot> {
            state.events().into_iter().filter_map(|envelope| match envelope.event {
                Event::PlaybackSnapshot { snapshot } => Some(snapshot),
                _ => None,
            }).collect()
        };
        let first = published(&state)
            .into_iter()
            .find(|snapshot| snapshot.queue.is_some())
            .expect("the selection must publish the queue once");
        assert_eq!(first.queue.as_ref().map(Vec::len), Some(2000));
        assert!(
            serde_json::to_vec(&first).unwrap().len() > 20_000,
            "sanity: the initial queue publication is genuinely large"
        );

        let commands = [
            ("payload-pause", Command::Pause),
            ("payload-resume", Command::Resume),
            ("payload-next", Command::Next),
            ("payload-previous", Command::Previous),
            ("payload-seek", Command::Seek { position_ms: 1_000 }),
        ];
        for (request_id, command) in commands {
            state.dispatch(envelope(request_id, command)).unwrap();
        }
        let owner = *state.playback_owner.lock().unwrap();
        let current = state.current_track.lock().unwrap().clone().expect("audible track");
        let _ = state.heartbeat_tick(owner, &current);

        let published = published(&state);
        for snapshot in published.iter().filter(|snapshot| snapshot.generation.0 != first.generation.0) {
            if snapshot.queue.is_some() {
                // Only a genuine queue change may carry the array; this test
                // performs none, so any repeat is the regression.
                panic!("transport must not repeat an unchanged queue: {snapshot:?}");
            }
            let bytes = serde_json::to_vec(snapshot).unwrap().len();
            assert!(
                bytes < 2_048,
                "transport snapshot must stay small, got {bytes} bytes"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Transport must not wait for the webview. Regression for the
    /// 2026-11-20 complaint: an in-flight `backend-event` emit held the
    /// publication mutex (and the heartbeat's playback-owner lock), so Pause
    /// and skips queued behind IPC.
    #[test]
    fn transport_ignores_a_blocked_event_delivery() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let home = std::env::temp_dir().join(format!("luno-blockprobe-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let state = AppState::new(16);
        let tracks: Vec<TrackId> = (0..100).map(|i| TrackId::new(format!("metadata:probe {i}:0")).unwrap()).collect();
        for id in &tracks {
            let path = home.join(format!("{}.m4a", id.0.replace(':', "_").replace(' ', "_")));
            std::fs::write(&path, b"fixture").unwrap();
            state.track_paths.lock().unwrap().insert(id.clone(), path);
        }
        state.set_event_sink(StdArc::new(|_| Ok(())));
        state.play_with_context_from(tracks[0].clone(), tracks.clone(), None).unwrap();
        wait_for_current_track(&state, &tracks[0]);
        // Remove the heartbeat so the only delivery in flight is the one this
        // test controls; otherwise its 400 ms publish races the assertion.
        state.tasks.cancel_key("playback-heartbeat");
        std::thread::sleep(Duration::from_millis(500));

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = StdArc::new(Mutex::new(release_rx));
        let blocking = StdArc::new(AtomicBool::new(true));
        let sink_blocking = blocking.clone();
        state.set_event_sink(StdArc::new(move |_| {
            if sink_blocking.load(Ordering::Acquire) {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(Duration::from_secs(5));
            }
            Ok(())
        }));
        // Delivery belongs to the sink pump; make it block inside the sink.
        state.start_event_delivery_pump();
        let publisher = {
            let state = state.clone();
            std::thread::spawn(move || {
                state.publish(state.event(Generation(1), Event::Error { error: ContractError {
                    code: ErrorCode::Internal, message: "slow webview".into(), retryable: false } }));
                // Give the pump a moment to enter the blocking sink.
                std::thread::sleep(Duration::from_millis(50));
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("sink should be entered");

        let done = StdArc::new(AtomicBool::new(false));
        let pause_state = state.clone();
        let pause_done = done.clone();
        let pause = std::thread::spawn(move || {
            pause_state.dispatch(envelope("pause-under-delivery", Command::Pause)).unwrap();
            pause_done.store(true, Ordering::Release);
        });
        std::thread::sleep(Duration::from_millis(400));
        let responsive = done.load(Ordering::Acquire);
        blocking.store(false, Ordering::Release);
        drop(release_tx);
        pause.join().unwrap();
        publisher.join().unwrap();
        let _ = std::fs::remove_dir_all(&home);
        assert!(responsive, "Pause must not wait for an in-flight event delivery to the webview");
    }
}
