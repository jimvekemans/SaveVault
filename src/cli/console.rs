//! Printing to stdout that survives a closed pipe.
//!
//! `save_game_manager --sync-all | head` closes the pipe after a few lines. The job is not
//! the reader's to stop: `println!` would panic on the first line written after that, and a
//! backup cut off half way would be reported as success. These macros stop printing and
//! carry on, so the job ends with its own exit code.

use std::fmt::Arguments;
use std::io::{ErrorKind, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static OUTPUT_GONE: AtomicBool = AtomicBool::new(false);

/// `print!` that ignores a closed stdout.
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::cli::console::write_out(format_args!($($arg)*))
    };
}

/// `println!` that ignores a closed stdout.
macro_rules! outln {
    () => {
        $crate::cli::console::write_out(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::cli::console::write_line(format_args!($($arg)*))
    };
}

pub(super) fn write_line(args: Arguments<'_>) {
    write_out(format_args!("{args}\n"));
}

pub(super) fn write_out(args: Arguments<'_>) {
    if OUTPUT_GONE.load(Ordering::Relaxed) {
        return;
    }
    let written = std::io::stdout().lock().write_fmt(args);
    if let Err(err) = written {
        stop_printing(&err);
    }
}

/// A reader that went away is expected (`| head`) and not worth a word. Any other failure,
/// such as a full disk behind `> file`, is said once.
fn stop_printing(err: &std::io::Error) {
    if !OUTPUT_GONE.swap(true, Ordering::Relaxed) && err.kind() != ErrorKind::BrokenPipe
    {
        eprintln!("SaveVault: its output could not be written ({err}); carrying on.");
    }
}

/// True once something could not be printed: nobody reads the output any more.
#[cfg(test)]
pub(super) fn output_is_gone() -> bool {
    OUTPUT_GONE.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_pipe_stops_printing_without_a_panic() {
        stop_printing(&std::io::Error::from(ErrorKind::BrokenPipe));

        assert!(output_is_gone());
        out!("never shown {}", 1);
        outln!("never shown {}", 2);
        outln!();
    }
}
