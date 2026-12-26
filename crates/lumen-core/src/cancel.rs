use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Atomic generation counters used to cancel stale decode/tile work in microseconds.
#[derive(Debug, Default)]
pub struct GenerationTracker {
    nav_gen: AtomicU64,
    tile_gen: AtomicU64,
    sample_gen: AtomicU64,
    compare_gen: AtomicU64,
    shutdown: AtomicBool,
}

impl GenerationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_nav(&self) -> u64 {
        self.nav_gen.load(Ordering::Acquire)
    }

    pub fn next_nav(&self) -> u64 {
        self.nav_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn set_nav(&self, value: u64) {
        self.nav_gen.fetch_max(value, Ordering::AcqRel);
    }

    pub fn current_tile(&self) -> u64 {
        self.tile_gen.load(Ordering::Acquire)
    }

    pub fn next_tile(&self) -> u64 {
        self.tile_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn set_tile(&self, value: u64) {
        self.tile_gen.fetch_max(value, Ordering::AcqRel);
    }

    pub fn current_sample(&self) -> u64 {
        self.sample_gen.load(Ordering::Acquire)
    }

    pub fn set_sample(&self, value: u64) {
        self.sample_gen.fetch_max(value, Ordering::AcqRel);
    }

    pub fn current_compare(&self) -> u64 {
        self.compare_gen.load(Ordering::Acquire)
    }

    pub fn set_compare(&self, value: u64) {
        self.compare_gen.fetch_max(value, Ordering::AcqRel);
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn token_for_nav(self: &Arc<Self>, expected_nav: u64) -> CancellationToken {
        CancellationToken {
            tracker: Arc::clone(self),
            expected_nav: Some(expected_nav),
            expected_tile: None,
        }
    }

    pub fn token_for_tile(
        self: &Arc<Self>,
        expected_nav: u64,
        expected_tile: u64,
    ) -> CancellationToken {
        CancellationToken {
            tracker: Arc::clone(self),
            expected_nav: Some(expected_nav),
            expected_tile: Some(expected_tile),
        }
    }

    pub fn never_cancelled() -> CancellationToken {
        CancellationToken {
            tracker: Arc::new(Self::new()),
            expected_nav: None,
            expected_tile: None,
        }
    }
}

/// Lightweight cancellation token checked at decode pipeline checkpoints.
#[derive(Debug, Clone)]
pub struct CancellationToken {
    tracker: Arc<GenerationTracker>,
    expected_nav: Option<u64>,
    expected_tile: Option<u64>,
}

impl CancellationToken {
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        if self.tracker.is_shutdown() {
            return true;
        }
        if let Some(expected) = self.expected_nav
            && self.tracker.current_nav() != expected
        {
            return true;
        }
        if let Some(expected) = self.expected_tile
            && self.tracker.current_tile() != expected
        {
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_generation_cancels_stale_tokens() {
        let tracker = Arc::new(GenerationTracker::new());
        let g1 = tracker.next_nav();
        let tok1 = tracker.token_for_nav(g1);
        assert!(!tok1.is_cancelled());

        let g2 = tracker.next_nav();
        let tok2 = tracker.token_for_nav(g2);
        assert!(tok1.is_cancelled());
        assert!(!tok2.is_cancelled());
    }

    #[test]
    fn shutdown_cancels_all_tokens() {
        let tracker = Arc::new(GenerationTracker::new());
        let g1 = tracker.next_nav();
        let tok = tracker.token_for_nav(g1);
        assert!(!tok.is_cancelled());
        tracker.shutdown();
        assert!(tok.is_cancelled());
    }
}
