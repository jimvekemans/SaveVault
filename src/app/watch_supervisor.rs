//! Keeps the game watcher alive, decided without any window: when it has stopped, when to
//! start it again, and what to tell the player meanwhile. Automatic snapshots after play
//! depend on it, so it stopping must not go unnoticed.

use std::time::{Duration, Instant};

/// Shortest wait before the first restart; it doubles after every stop that follows soon.
const FIRST_RETRY: Duration = Duration::from_secs(2);
/// Longest wait between restarts.
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);
/// A watcher that ran this long counts as working again: the next stop starts over at
/// [`FIRST_RETRY`].
const STABLE_AFTER: Duration = Duration::from_secs(60);

/// What the window knows about its watcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WatcherState {
    Running {
        since: Instant,
    },
    /// It ended with `reason`; it is started again at `retry_at`.
    Stopped {
        reason: String,
        retry_at: Instant,
        stops_in_a_row: u32,
    },
}

#[derive(Debug)]
pub(super) struct WatcherSupervisor {
    state: WatcherState,
    stops_in_a_row: u32,
}

impl WatcherSupervisor {
    pub(super) fn started(now: Instant) -> Self {
        Self {
            state: WatcherState::Running { since: now },
            stops_in_a_row: 0,
        }
    }

    /// The watcher ended (it said why, or its channel closed). Returns the sentence for the
    /// log and the status bar, only the first time for one stop.
    pub(super) fn stopped(&mut self, reason: &str, now: Instant) -> Option<String> {
        if matches!(self.state, WatcherState::Stopped { .. }) {
            return None;
        }
        if let WatcherState::Running { since } = self.state
            && now.duration_since(since) >= STABLE_AFTER
        {
            self.stops_in_a_row = 0;
        }
        self.stops_in_a_row += 1;
        let wait = retry_wait(self.stops_in_a_row);
        self.state = WatcherState::Stopped {
            reason: reason.to_string(),
            retry_at: now + wait,
            stops_in_a_row: self.stops_in_a_row,
        };
        Some(format!(
            "The game watcher stopped ({reason}). Backups after playing are on hold until it is running again; SaveVault starts it again in {}.",
            describe_wait(wait)
        ))
    }

    /// True when a stopped watcher should be started again now.
    pub(super) fn restart_due(&self, now: Instant) -> bool {
        matches!(&self.state, WatcherState::Stopped { retry_at, .. } if now >= *retry_at)
    }

    /// The new watcher is running.
    pub(super) fn restarted(&mut self, now: Instant) -> String {
        self.state = WatcherState::Running { since: now };
        "The game watcher is running again.".to_string()
    }

    /// The new watcher could not even be started: try again later, longer.
    pub(super) fn restart_failed(&mut self, error: &str, now: Instant) -> String {
        self.stops_in_a_row += 1;
        let wait = retry_wait(self.stops_in_a_row);
        self.state = WatcherState::Stopped {
            reason: error.to_string(),
            retry_at: now + wait,
            stops_in_a_row: self.stops_in_a_row,
        };
        format!(
            "The game watcher could not be started ({error}). SaveVault tries again in {}.",
            describe_wait(wait)
        )
    }

    #[cfg(test)]
    pub(super) fn is_running(&self) -> bool {
        matches!(self.state, WatcherState::Running { .. })
    }

    /// What the status bar says while the watcher is not running.
    pub(super) fn notice(&self, now: Instant) -> Option<String> {
        match &self.state {
            WatcherState::Running { .. } => None,
            WatcherState::Stopped {
                reason, retry_at, ..
            } => Some(format!(
                "The game watcher stopped ({reason}), so games are not noticed and nothing is backed up after play. Starting it again in {}.",
                describe_wait(retry_at.saturating_duration_since(now))
            )),
        }
    }
}

/// 2 s, 4 s, 8 s ... up to five minutes.
fn retry_wait(stops_in_a_row: u32) -> Duration {
    let doublings = stops_in_a_row.saturating_sub(1).min(16);
    FIRST_RETRY
        .saturating_mul(1u32 << doublings)
        .min(LONGEST_RETRY)
}

fn describe_wait(wait: Duration) -> String {
    let seconds = wait.as_secs().max(1);
    if seconds >= 60 {
        format!("{} min", seconds.div_ceil(60))
    } else {
        format!("{seconds} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_running_watcher_has_nothing_to_say() {
        let start = Instant::now();
        let supervisor = WatcherSupervisor::started(start);

        assert!(supervisor.is_running());
        assert_eq!(supervisor.notice(start), None);
        assert!(!supervisor.restart_due(start + secs(3600)));
    }

    #[test]
    fn a_watcher_that_stops_is_reported_once_and_restarted_after_a_short_wait() {
        let start = Instant::now();
        let mut supervisor = WatcherSupervisor::started(start);

        let first = supervisor.stopped("it crashed (boom)", start + secs(10));
        let again = supervisor.stopped("its channel closed", start + secs(10));

        let text = first.expect("the stop is reported");
        assert!(text.contains("boom") && text.contains("2 s"), "{text}");
        assert_eq!(again, None, "one stop is one report");
        assert!(!supervisor.restart_due(start + secs(11)));
        assert!(supervisor.restart_due(start + secs(12)));
        assert!(!supervisor.is_running());
    }

    #[test]
    fn the_status_bar_says_what_is_not_happening_while_it_is_down() {
        let start = Instant::now();
        let mut supervisor = WatcherSupervisor::started(start);
        supervisor.stopped("it crashed (boom)", start);

        let notice = supervisor.notice(start + secs(1)).expect("a notice");

        assert!(notice.contains("boom"));
        assert!(notice.contains("nothing is backed up after play"));
        assert!(notice.contains("1 s"), "{notice}");
    }

    #[test]
    fn stops_that_keep_coming_wait_twice_as_long_each_time_up_to_five_minutes() {
        let mut now = Instant::now();
        let mut supervisor = WatcherSupervisor::started(now);
        let mut waits = Vec::new();

        for _ in 0..10 {
            supervisor.stopped("it crashed", now);
            let WatcherState::Stopped { retry_at, .. } = supervisor.state.clone()
            else {
                panic!("stopped");
            };
            waits.push(retry_at.duration_since(now).as_secs());
            now = retry_at;
            supervisor.restarted(now);
            // It dies again at once.
            now += secs(1);
        }

        assert_eq!(waits, [2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
    }

    #[test]
    fn a_watcher_that_ran_for_a_while_starts_the_waits_over() {
        let start = Instant::now();
        let mut supervisor = WatcherSupervisor::started(start);
        supervisor.stopped("it crashed", start);
        supervisor.restarted(start + secs(2));
        supervisor.stopped("it crashed", start + secs(3));
        supervisor.restarted(start + secs(7));

        supervisor.stopped("it crashed", start + secs(7 + 600));

        let WatcherState::Stopped { retry_at, .. } = supervisor.state.clone() else {
            panic!("stopped");
        };
        assert_eq!(retry_at, start + secs(7 + 600 + 2));
    }

    #[test]
    fn a_restart_that_fails_waits_longer_and_says_so() {
        let start = Instant::now();
        let mut supervisor = WatcherSupervisor::started(start);
        supervisor.stopped("it crashed", start);

        let text = supervisor.restart_failed("no more threads", start + secs(2));

        assert!(
            text.contains("no more threads") && text.contains("4 s"),
            "{text}"
        );
        assert!(!supervisor.is_running());
        assert!(supervisor.restart_due(start + secs(6)));
    }
}
