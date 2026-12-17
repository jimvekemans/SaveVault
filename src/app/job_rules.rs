//! What the window does about a running job, decided without any window: how a job that
//! panics is reported, and what asking to close the window means while a job runs.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// How a job's thread ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum JobEnd<R> {
    Finished(R),
    /// The job panicked. Nothing it did to its copy of the settings can be trusted.
    Panicked {
        message: String,
    },
}

/// Runs `work`, turning a panic into [`JobEnd::Panicked`] so the caller can report it and
/// release what it holds.
pub(super) fn run_catching<R>(work: impl FnOnce() -> R) -> JobEnd<R> {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(result) => JobEnd::Finished(result),
        Err(payload) => JobEnd::Panicked {
            message: panic_message(payload.as_ref()),
        },
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".to_string())
}

/// What to tell the player when job `title` panicked with `message`.
pub(super) fn crash_report(title: &str, message: &str) -> String {
    format!(
        "{title} stopped unexpectedly ({message}). Your own changes to the settings were kept, but nothing this job did was recorded in them. Details are in the Activity log; run it again, and report it if it keeps happening."
    )
}

/// What a request to close the window means.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CloseDecision {
    /// Nothing is running: the window may close.
    CloseNow,
    /// A job is running. Closing would kill it between two steps, so the window stays open,
    /// says what it waits for, and closes when the job has ended.
    WaitFor { job: String },
}

/// `running_job` is the title of the job in progress, if there is one.
pub(super) fn decide_close(running_job: Option<&str>) -> CloseDecision {
    match running_job {
        Some(job) => CloseDecision::WaitFor {
            job: job.to_string(),
        },
        None => CloseDecision::CloseNow,
    }
}

/// What the top bar shows while the window waits to close.
pub(super) fn waiting_to_close_label(job: &str) -> String {
    format!("{job} (SaveVault closes when this is done)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_finishes_gives_its_result() {
        assert_eq!(run_catching(|| 7), JobEnd::Finished(7));
    }

    #[test]
    fn a_job_that_panics_is_caught_with_its_message() {
        let literal = run_catching(|| -> u8 { panic!("disk went away") });
        let formatted = run_catching(|| -> u8 { panic!("game {} broke", 3) });

        assert_eq!(
            literal,
            JobEnd::Panicked {
                message: "disk went away".into()
            }
        );
        assert_eq!(
            formatted,
            JobEnd::Panicked {
                message: "game 3 broke".into()
            }
        );
    }

    #[test]
    fn the_crash_report_names_the_job_and_says_the_players_edits_were_kept() {
        let text = crash_report("Backing up everything", "index out of bounds");

        assert!(text.starts_with("Backing up everything stopped unexpectedly"));
        assert!(text.contains("index out of bounds"));
        assert!(text.contains("kept"));
    }

    #[test]
    fn closing_waits_for_a_running_job_and_otherwise_closes_at_once() {
        assert_eq!(decide_close(None), CloseDecision::CloseNow);
        assert_eq!(
            decide_close(Some("Restoring snapshot abc1234")),
            CloseDecision::WaitFor {
                job: "Restoring snapshot abc1234".into()
            }
        );
    }

    #[test]
    fn the_top_bar_says_what_the_window_waits_for() {
        let label = waiting_to_close_label("Backing up everything");

        assert!(label.contains("Backing up everything"));
        assert!(label.contains("closes"));
    }
}
