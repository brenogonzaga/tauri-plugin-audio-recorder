use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::models::{RecordingState, RecordingStatus};

/// Locks plain data. A panic elsewhere cannot leave these values half
/// written, so a poisoned mutex must not take every later command down too.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `get_status` reports, readable without waiting on the recording
/// thread.
#[derive(Default)]
pub struct SharedStatus {
    current: Mutex<(RecordingState, Option<String>)>,
    duration_ms: AtomicU64,
}

impl SharedStatus {
    pub fn begin(&self, output_path: String) {
        self.set_duration(0);
        *lock(&self.current) = (RecordingState::Recording, Some(output_path));
    }

    pub fn end(&self) {
        *lock(&self.current) = (RecordingState::Idle, None);
        self.set_duration(0);
    }

    pub fn set_state(&self, state: RecordingState) {
        lock(&self.current).0 = state;
    }

    pub fn set_duration(&self, duration_ms: u64) {
        self.duration_ms.store(duration_ms, Ordering::Relaxed);
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> RecordingStatus {
        let (state, output_path) = lock(&self.current).clone();
        RecordingStatus {
            state,
            duration_ms: self.duration_ms(),
            output_path,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_a_recording_from_start_to_finish() {
        let status = SharedStatus::default();
        assert_eq!(status.snapshot().state, RecordingState::Idle);

        status.begin("/tmp/a.wav".into());
        status.set_duration(1_500);
        let running = status.snapshot();
        assert_eq!(running.state, RecordingState::Recording);
        assert_eq!(running.duration_ms, 1_500);
        assert_eq!(running.output_path.as_deref(), Some("/tmp/a.wav"));

        status.set_state(RecordingState::Paused);
        assert_eq!(status.snapshot().state, RecordingState::Paused);

        status.end();
        let idle = status.snapshot();
        assert_eq!(idle.state, RecordingState::Idle);
        assert_eq!(idle.duration_ms, 0);
        assert_eq!(idle.output_path, None);
    }

    #[test]
    fn survives_a_poisoned_mutex() {
        let mutex = Mutex::new(7);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = mutex.lock().unwrap();
            panic!("boom");
        }));
        assert_eq!(*lock(&mutex), 7);
    }
}
