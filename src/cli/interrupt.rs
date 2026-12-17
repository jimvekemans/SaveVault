//! Ctrl-C. The first one asks the running command to stop at its next safe point (between two
//! games), so what was done is kept and the command ends with exit code 130. A second one
//! stops the program at once.

use super::{CliError, CliResult};
use std::sync::atomic::{AtomicU8, Ordering};

static PRESSES: AtomicU8 = AtomicU8::new(0);

/// What a press of Ctrl-C means right now.
#[cfg(any(unix, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    /// The command is asked to stop when it can.
    StopWhenSafe,
    /// It was asked already: stop now.
    StopNow,
}

#[cfg(any(unix, test))]
fn register_press() -> Press {
    if PRESSES.fetch_add(1, Ordering::SeqCst) == 0 {
        Press::StopWhenSafe
    } else {
        Press::StopNow
    }
}

/// True once Ctrl-C was pressed and not forgotten since.
pub(super) fn requested() -> bool {
    PRESSES.load(Ordering::SeqCst) > 0
}

/// `Err(Interrupted)` once Ctrl-C was pressed.
pub(super) fn check() -> CliResult<()> {
    if requested() {
        return Err(CliError::Interrupted);
    }
    Ok(())
}

/// Takes back a press that was meant for something else: the terminal sends Ctrl-C to a
/// wrapped game as well, and when that is what ended the game, the backup after it still runs.
pub(super) fn forget() {
    PRESSES.store(0, Ordering::SeqCst);
}

#[cfg(unix)]
extern "C" fn handle_sigint(_sig: libc::c_int) {
    if register_press() == Press::StopNow {
        #[allow(unsafe_code)]
        // SAFETY: `_exit` is async-signal-safe and takes a plain status.
        unsafe {
            libc::_exit(130);
        }
    }
}

#[cfg(unix)]
pub(super) fn install() {
    #[allow(unsafe_code)]
    // SAFETY: `handle_sigint` only does an atomic update and `_exit`, which are
    // async-signal-safe.
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_sigint as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
pub(super) fn install() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The counter is process-wide: tests that use it take turns.
    static TURN: Mutex<()> = Mutex::new(());

    #[test]
    fn the_first_press_asks_to_stop_and_the_second_stops_at_once() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        forget();

        assert!(check().is_ok());
        assert_eq!(register_press(), Press::StopWhenSafe);
        assert!(matches!(check(), Err(CliError::Interrupted)));
        assert_eq!(register_press(), Press::StopNow);
        forget();
    }

    #[test]
    fn a_press_that_ended_a_wrapped_game_can_be_taken_back() {
        let _turn = TURN.lock().unwrap_or_else(|p| p.into_inner());
        forget();
        register_press();

        forget();

        assert!(!requested());
        assert!(check().is_ok());
        assert_eq!(
            register_press(),
            Press::StopWhenSafe,
            "the next press counts as a first"
        );
        forget();
    }
}
