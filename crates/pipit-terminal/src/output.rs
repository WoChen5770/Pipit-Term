use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

const WINDOW: Duration = Duration::from_millis(250);
const SETTLE: Duration = Duration::from_millis(750);

struct RateState {
    started: Instant,
    bytes: usize,
    chunks: usize,
    last_high_rate: Option<Instant>,
}

pub(crate) struct OutputProtection {
    state: Mutex<RateState>,
    active: AtomicBool,
}

impl Default for OutputProtection {
    fn default() -> Self {
        Self {
            state: Mutex::new(RateState {
                started: Instant::now(),
                bytes: 0,
                chunks: 0,
                last_high_rate: None,
            }),
            active: AtomicBool::new(false),
        }
    }
}

impl OutputProtection {
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
    pub fn observe(&self, bytes: usize) {
        self.observe_at(bytes, Instant::now());
    }

    fn observe_at(&self, bytes: usize, now: Instant) {
        let mut state = self.state.lock();
        if now.duration_since(state.started) >= WINDOW {
            state.started = now;
            state.bytes = 0;
            state.chunks = 0;
        }
        state.bytes = state.bytes.saturating_add(bytes);
        state.chunks += 1;
        if state.bytes >= 128 * 1024 || state.chunks >= 128 {
            state.last_high_rate = Some(now);
            self.active.store(true, Ordering::Release);
        }
    }

    pub fn refresh(&self) -> bool {
        self.refresh_at(Instant::now())
    }

    fn refresh_at(&self, now: Instant) -> bool {
        let active = self
            .state
            .lock()
            .last_high_rate
            .is_some_and(|last| now.duration_since(last) < SETTLE);
        self.active.swap(active, Ordering::AcqRel) != active
    }

    pub fn clear(&self) {
        let mut state = self.state.lock();
        state.started = Instant::now();
        state.bytes = 0;
        state.chunks = 0;
        state.last_high_rate = None;
        self.active.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_protection_settles_after_a_burst_even_with_quiet_followup_output() {
        let protection = OutputProtection::default();
        let now = Instant::now();
        protection.observe_at(128 * 1024, now);
        assert!(protection.is_active());
        protection.observe_at(10, now + WINDOW);
        assert!(protection.refresh_at(now + SETTLE + Duration::from_millis(1)));
        assert!(!protection.is_active());
        protection.observe_at(128 * 1024, now + Duration::from_secs(2));
        protection.clear();
        assert!(!protection.is_active());
    }
}
