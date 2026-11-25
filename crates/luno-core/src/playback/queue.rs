use crate::contracts::{PlaylistId, TrackId};

pub const HISTORY_LIMIT: usize = 100;

/// Seed each shuffle from the operating system's CSPRNG. The fallback only
/// exists for an OS entropy failure; its counter separates consecutive calls.
static SHUFFLE_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn seed_from_entropy() -> u64 {
    let mut bytes = [0_u8; 8];
    if getrandom::fill(&mut bytes).is_ok() { return u64::from_ne_bytes(bytes); }
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let calls = SHUFFLE_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id() as u64;
    nanos ^ (calls.wrapping_mul(0x9E3779B97F4A7C15)) ^ (pid << 32)
}

/// One xorshift64* step (nonzero state required). Pure so shuffle
/// permutations are deterministically unit-testable via injected seeds.
fn next_random(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545F4914F6CDD1D)
}

/// Fisher-Yates over `len` positions, deterministic for a given seed. Returns
/// a permutation of `0..len`. Pure; unit-tested for validity, reproducibility,
/// and seed sensitivity.
pub fn shuffled_order(len: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut rng = seed | 1;
    for i in (1..order.len()).rev() {
        let j = (next_random(&mut rng) % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    order
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode { Off, One, All }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueState {
    physical: Vec<TrackId>, original: Vec<TrackId>, current_index: Option<usize>,
    user_queue_count: usize, shuffle: bool, repeat: RepeatMode, source_playlist_id: Option<PlaylistId>,
    history: Vec<TrackId>, previews: Vec<TrackId>,
    /// Bumped whenever the physical order changes. Playback snapshots carry
    /// the queue only when this differs from the last published revision, so
    /// heartbeats and transport acknowledgements stay O(1). Index-only moves
    /// (next/previous) do not change the queue and do not bump it.
    revision: u64,
}

impl Default for QueueState {
    fn default() -> Self { Self { physical: vec![], original: vec![], current_index: None, user_queue_count: 0, shuffle: false, repeat: RepeatMode::Off, source_playlist_id: None, history: vec![], previews: vec![], revision: 0 } }
}

impl QueueState {
    pub fn new() -> Self { Self::default() }
    pub fn queue(&self) -> &[TrackId] { &self.physical }
    pub fn current_index(&self) -> Option<usize> { self.current_index }
    pub fn current(&self) -> Option<&TrackId> { self.current_index.and_then(|i| self.physical.get(i)) }
    pub fn user_queue_count(&self) -> usize { self.user_queue_count }
    pub fn history(&self) -> &[TrackId] { &self.history }
    pub fn previews(&self) -> &[TrackId] { &self.previews }
    pub fn shuffle(&self) -> bool { self.shuffle }
    pub fn repeat(&self) -> RepeatMode { self.repeat }
    pub fn source_playlist_id(&self) -> Option<&PlaylistId> { self.source_playlist_id.as_ref() }
    pub fn revision(&self) -> u64 { self.revision }
    fn touch(&mut self) { self.revision = self.revision.wrapping_add(1); }
    pub fn set_source_playlist_id(&mut self, playlist_id: Option<PlaylistId>) { self.source_playlist_id = playlist_id; }

    pub fn play_with_context(&mut self, track: TrackId, context: Vec<TrackId>) {
        self.source_playlist_id = None;
        // Selecting within the context already playing is a position move, not a
        // queue change: keep the current (possibly shuffled) order and, crucially,
        // the revision. Bumping the revision here re-shipped every context id in
        // the selection acknowledgement/event on every row click — 4 298 ids
        // (~250 KB) per click, which backed up the webview and turned random
        // song picks into multi-second delays. A genuinely different context
        // (new scope or order) still rebuilds as before.
        if !self.physical.is_empty() && context == self.original {
            if let Some(index) = self.physical.iter().position(|id| id == &track) {
                self.current_index = Some(index);
                return;
            }
        }
        self.physical = context; self.original = self.physical.clone(); self.user_queue_count = 0; self.touch();
        self.current_index = self.physical.iter().position(|id| id == &track).or_else(|| (!self.physical.is_empty()).then_some(0));
        if self.shuffle { self.shuffle_current_first(); }
    }

    pub fn play_next<I: IntoIterator<Item = TrackId>>(&mut self, tracks: I) {
        let items: Vec<_> = tracks.into_iter().collect(); if items.is_empty() { return; }
        if self.physical.is_empty() { self.play_with_context(items[0].clone(), items); self.user_queue_count = self.physical.len().saturating_sub(1); return; }
        let at = self.current_index.map_or(0, |i| i + 1).min(self.physical.len());
        for item in items.iter().rev() { self.physical.insert(at, item.clone()); }
        self.user_queue_count += items.len(); self.sync_original(&items, true); self.touch();
    }

    pub fn add_to_queue<I: IntoIterator<Item = TrackId>>(&mut self, tracks: I) {
        let items: Vec<_> = tracks.into_iter().collect(); if items.is_empty() { return; }
        if self.physical.is_empty() { return self.play_next(items); }
        let at = self.current_index.map_or(0, |i| i + 1 + self.user_queue_count).min(self.physical.len());
        for (offset, item) in items.iter().enumerate() { self.physical.insert(at + offset, item.clone()); }
        self.user_queue_count += items.len(); self.sync_original(&items, false); self.touch();
    }

    fn sync_original(&mut self, items: &[TrackId], next: bool) {
        if self.original.is_empty() { self.original = self.physical.clone(); return; }
        let current = self.current().cloned();
        let at = current.and_then(|c| self.original.iter().position(|x| x == &c)).map(|i| if next { i + 1 } else { i + 1 + self.user_queue_count - items.len() }).unwrap_or(self.original.len());
        for (offset, item) in items.iter().enumerate() { self.original.insert((at + offset).min(self.original.len()), item.clone()); }
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        self.touch();
        if self.shuffle { self.original = self.physical.clone(); self.shuffle_current_first(); }
        else if let Some(current) = self.current().cloned() { self.physical = self.original.clone(); self.current_index = self.physical.iter().position(|x| x == &current); }
    }

    fn shuffle_current_first(&mut self) {
        let Some(current) = self.current().cloned() else { return; };
        let rest: Vec<_> = self.physical.iter().filter(|x| **x != current).cloned().collect();
        // Fisher-Yates from an OS-random seed; current stays first when
        // shuffle is toggled during playback. Shuffled Play chooses a random
        // current song before entering this path.
        let order = shuffled_order(rest.len(), seed_from_entropy());
        let shuffled: Vec<TrackId> = order.into_iter().map(|i| rest[i].clone()).collect();
        self.physical = std::iter::once(current).chain(shuffled).collect();
        self.current_index = Some(0);
        self.touch();
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) { self.repeat = mode; }
    pub fn next(&mut self) -> Option<&TrackId> {
        let index = self.current_index?; if self.repeat == RepeatMode::One { return self.current(); }
        if index + 1 < self.physical.len() { self.current_index = Some(index + 1); self.user_queue_count = self.user_queue_count.saturating_sub(1); }
        else if self.repeat == RepeatMode::All && !self.physical.is_empty() { self.current_index = Some(0); self.user_queue_count = 0; } else { return None; }
        self.current()
    }
    pub fn previous(&mut self) -> Option<&TrackId> { let index = self.current_index?; self.user_queue_count = 0; self.current_index = Some(index.saturating_sub(1)); self.current() }
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.physical.len() { return false; }
        self.physical.remove(index);
        self.touch();
        if let Some(current) = self.current_index {
            self.current_index = if self.physical.is_empty() { None } else if index < current { Some(current - 1) } else if index == current { Some(current.min(self.physical.len() - 1)) } else { Some(current) };
        }
        self.user_queue_count = self.user_queue_count.min(self.physical.len());
        true
    }
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from >= self.physical.len() || to >= self.physical.len() { return false; }
        let item = self.physical.remove(from);
        self.physical.insert(to, item);
        self.touch();
        if let Some(current) = self.current_index {
            self.current_index = if current == from { Some(to) } else if from < current && current <= to { Some(current - 1) } else if to <= current && current < from { Some(current + 1) } else { Some(current) };
        }
        true
    }
    /// Establishes a new physical queue and its unshuffled source order.
    pub fn replace(&mut self, queue: Vec<TrackId>, index: usize) {
        self.original = queue.clone();
        self.project(queue, index);
        self.touch();
    }

    /// Applies a temporary traversal or restores it after a recommendation.
    /// Only an explicit library context may redefine the unshuffled order.
    pub fn project(&mut self, queue: Vec<TrackId>, index: usize) {
        if index >= queue.len() {
            self.clear();
            return;
        }
        self.physical = queue;
        self.current_index = Some(index);
        self.user_queue_count = 0;
        self.touch();
    }

    pub fn record_started(&mut self, track: TrackId, transient: bool) { if transient { return; } self.history.retain(|id| id != &track); self.history.insert(0, track); self.history.truncate(HISTORY_LIMIT); }
    pub fn clear_history(&mut self) { self.history.clear(); }
    pub fn clear(&mut self) { self.physical.clear(); self.original.clear(); self.current_index = None; self.user_queue_count = 0; self.source_playlist_id = None; self.previews.clear(); self.touch(); }
    pub fn start_preview<I: IntoIterator<Item = TrackId>>(&mut self, tracks: I) { self.previews = tracks.into_iter().collect(); }
    pub fn end_preview(&mut self) { self.previews.clear(); }
}

#[cfg(test)]
mod shuffle_tests {
    use super::*;

    fn id(name: &str) -> TrackId { TrackId::new(format!("metadata:{name}:0")).unwrap() }

    #[test]
    fn same_context_selection_keeps_order_revision_and_shuffle() {
        // Row-clicking another song in the same library used to rebuild the
        // queue and bump the revision, re-shipping thousands of ids in the
        // acknowledgement and event. It must now be a pure position move.
        let context: Vec<TrackId> = (0..24).map(|n| id(&format!("t{n}"))).collect();
        let mut queue = QueueState::new();
        queue.play_with_context(context[3].clone(), context.clone());
        let revision = queue.revision();
        queue.toggle_shuffle();
        let shuffled = queue.queue().to_vec();
        let shuffled_revision = queue.revision();
        let target = shuffled[9].clone();

        queue.play_with_context(target.clone(), context.clone());

        assert_eq!(queue.current(), Some(&target));
        assert_eq!(queue.queue(), shuffled.as_slice(), "shuffle order must survive a row click");
        assert_eq!(queue.revision(), shuffled_revision, "queue payload must not be re-shipped");
        assert!(queue.revision() > revision, "the shuffle toggle itself still changes the queue");
    }

    #[test]
    fn same_context_selection_without_shuffle_only_moves_the_position() {
        let context: Vec<TrackId> = (0..8).map(|n| id(&format!("s{n}"))).collect();
        let mut queue = QueueState::new();
        queue.play_with_context(context[0].clone(), context.clone());
        let revision = queue.revision();

        queue.play_with_context(context[5].clone(), context.clone());

        assert_eq!(queue.queue(), context.as_slice());
        assert_eq!(queue.current(), Some(&context[5]));
        assert_eq!(queue.revision(), revision);
    }

    #[test]
    fn a_different_context_rebuilds_and_bumps_the_revision() {
        let first: Vec<TrackId> = (0..5).map(|n| id(&format!("a{n}"))).collect();
        let second: Vec<TrackId> = (0..5).map(|n| id(&format!("b{n}"))).collect();
        let mut queue = QueueState::new();
        queue.play_with_context(first[0].clone(), first.clone());
        let revision = queue.revision();
        queue.play_with_context(second[2].clone(), second.clone());
        assert_eq!(queue.queue(), second.as_slice());
        assert_eq!(queue.current(), Some(&second[2]));
        assert!(queue.revision() > revision);
    }

    #[test]
    fn shuffled_order_is_a_permutation_and_seed_stable() {
        let order = shuffled_order(64, 42);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, Vec::<usize>::from_iter(0..64), "must be a permutation");
        assert_eq!(shuffled_order(64, 42), order, "same seed must reproduce");
        assert_eq!(shuffled_order(0, 7), Vec::<usize>::new());
        assert_eq!(shuffled_order(1, 9), vec![0]);
    }

    #[test]
    fn shuffle_produces_different_orders_across_instances() {
        // The 2026-08-25 complaint: every app launch shuffled identically.
        // Distinct instances (distinct entropy) must diverge; current stays
        // first in every one.
        let queue_input: Vec<TrackId> = (0..24).map(|n| id(&format!("t{n}"))).collect();
        let mut seen_rest_orders = std::collections::HashSet::new();
        for _ in 0..8 {
            let mut q = QueueState::new();
            q.play_with_context(id("t0"), queue_input.clone());
            q.toggle_shuffle();
            assert_eq!(q.current(), Some(&id("t0")), "current must stay first");
            let rest: Vec<_> = q.queue()[1..].to_vec();
            seen_rest_orders.insert(rest);
        }
        assert!(seen_rest_orders.len() >= 2, "shuffle must not be deterministic across instances (got {seen_rest_orders:?})");
    }

    #[test]
    fn toggle_off_restores_true_original_even_after_many_shuffles() {
        let original: Vec<TrackId> = ["a", "b", "c", "d", "e"].iter().map(|n| id(n)).collect();
        let mut q = QueueState::new();
        q.play_with_context(id("c"), original.clone());
        for _ in 0..5 {
            q.toggle_shuffle();
            q.toggle_shuffle();
        }
        q.toggle_shuffle(); // ON
        assert_ne!(q.queue(), &original);
        q.toggle_shuffle(); // OFF
        assert_eq!(q.queue(), &original, "original order must survive repeated shuffles");
    }

    #[test]
    fn temporary_recommendation_projection_preserves_shuffle_source_order() {
        let original: Vec<_> = ["a", "b", "c", "d", "e"].into_iter().map(id).collect();
        let mut q = QueueState::new();
        q.play_with_context(id("c"), original.clone());
        q.toggle_shuffle();
        let shuffled = q.queue().to_vec();
        let mut projected = shuffled.clone();
        projected.insert(1, id("recommendation"));
        q.project(projected, 1);
        assert!(q.shuffle());
        q.project(shuffled.clone(), 2);
        let selected = shuffled[2].clone();
        q.toggle_shuffle();
        assert_eq!(q.queue(), original);
        assert_eq!(q.current(), Some(&selected));
    }
}
