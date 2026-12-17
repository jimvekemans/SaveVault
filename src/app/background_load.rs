//! Loads something slow (the snapshot list of a game, for one) on another thread, so the
//! window keeps drawing and answering while it works.

use std::sync::mpsc::{self, Receiver, TryRecvError};

/// One load at a time, for the thing `K` names. Asking for another thing drops the first
/// load's result when it arrives; asking again for the same thing while it loads does nothing.
pub(super) struct BackgroundLoad<K, T> {
    /// Raised by [`invalidate`](Self::invalidate): results of earlier requests are stale.
    generation: u64,
    in_flight: Option<InFlight<K, T>>,
}

struct InFlight<K, T> {
    key: K,
    generation: u64,
    result: Receiver<T>,
}

impl<K: PartialEq, T: Send + 'static> BackgroundLoad<K, T> {
    pub(super) fn new() -> Self {
        Self {
            generation: 0,
            in_flight: None,
        }
    }

    /// What is loaded, or being loaded, no longer matches what is on disk: forget it. The next
    /// [`request`](Self::request) loads again.
    pub(super) fn invalidate(&mut self) {
        self.generation += 1;
        self.in_flight = None;
    }

    /// True while the load of `key` that is still wanted has not finished.
    pub(super) fn is_loading_for(&self, key: &K) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|load| load.key == *key && load.generation == self.generation)
    }

    /// Starts `work` on its own thread, unless `key` is already loading. `wake` is called
    /// when the result is ready, so the window can draw it.
    pub(super) fn request(
        &mut self,
        key: K,
        work: impl FnOnce() -> T + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.is_loading_for(&key) {
            return;
        }
        let (tx, result) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("savevault-load".into())
            .spawn(move || {
                if tx.send(work()).is_ok() {
                    wake();
                }
            });
        // A thread that cannot start leaves nothing in flight; the next request tries again.
        self.in_flight = spawned.ok().map(|_| InFlight {
            key,
            generation: self.generation,
            result,
        });
    }

    /// The finished load, if it is still the one wanted.
    pub(super) fn poll(&mut self) -> Option<(K, T)> {
        let load = self.in_flight.take()?;
        match load.result.try_recv() {
            Ok(value) if load.generation == self.generation => Some((load.key, value)),
            Ok(_) | Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => {
                self.in_flight = Some(load);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn wait_for<K: PartialEq, T: Send + 'static>(
        load: &mut BackgroundLoad<K, T>,
    ) -> Option<(K, T)> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(done) = load.poll() {
                return Some(done);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn a_slow_load_does_not_hold_up_the_caller() {
        let mut load = BackgroundLoad::new();
        let asked = Instant::now();

        load.request(
            "game",
            || {
                std::thread::sleep(Duration::from_millis(400));
                7
            },
            || {},
        );

        assert!(
            asked.elapsed() < Duration::from_millis(200),
            "asking took {:?}",
            asked.elapsed()
        );
        assert!(load.poll().is_none(), "nothing yet");
        assert!(load.is_loading_for(&"game"));
        assert_eq!(wait_for(&mut load), Some(("game", 7)));
        assert!(!load.is_loading_for(&"game"));
    }

    #[test]
    fn the_result_of_a_selection_that_was_left_is_dropped() {
        let mut load = BackgroundLoad::new();
        load.request(
            "first",
            || {
                std::thread::sleep(Duration::from_millis(150));
                1
            },
            || {},
        );

        load.request("second", || 2, || {});

        assert_eq!(wait_for(&mut load), Some(("second", 2)));
        std::thread::sleep(Duration::from_millis(250));
        assert!(load.poll().is_none(), "the first result never shows up");
    }

    #[test]
    fn asking_again_for_what_is_already_loading_starts_nothing_new() {
        let mut load = BackgroundLoad::new();
        let started = Arc::new(AtomicUsize::new(0));
        for _ in 0..5 {
            let started = started.clone();
            load.request(
                "game",
                move || {
                    started.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(100));
                    1
                },
                || {},
            );
        }

        assert_eq!(wait_for(&mut load), Some(("game", 1)));

        assert_eq!(started.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn what_was_loading_when_the_data_changed_is_ignored_and_loaded_again() {
        let mut load = BackgroundLoad::new();
        load.request(
            "game",
            || {
                std::thread::sleep(Duration::from_millis(100));
                "old"
            },
            || {},
        );

        load.invalidate();
        assert!(!load.is_loading_for(&"game"));
        load.request("game", || "new", || {});

        assert_eq!(wait_for(&mut load), Some(("game", "new")));
        std::thread::sleep(Duration::from_millis(200));
        assert!(load.poll().is_none(), "the old result is gone");
    }

    #[test]
    fn the_window_is_woken_when_the_result_is_ready() {
        let mut load = BackgroundLoad::new();
        let woken = Arc::new(AtomicUsize::new(0));
        let signal = woken.clone();

        load.request(
            "game",
            || 3,
            move || {
                signal.fetch_add(1, Ordering::SeqCst);
            },
        );

        assert_eq!(wait_for(&mut load), Some(("game", 3)));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
    }
}
