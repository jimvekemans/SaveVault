// Double-clicking SaveVault.exe must not open a console window behind the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use save_game_manager::cli::{self, Next};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        attach_to_parent_console();
        exit_quietly_on_broken_pipe();
    }
    match cli::run(args)? {
        Next::OpenDesktopApp(start_window) => save_game_manager::app::run(start_window),
        Next::Exit(exit) => std::process::exit(exit.code()),
    }
}

/// `savevault --status | head` closes the pipe early; that is not an error worth a panic.
fn exit_quietly_on_broken_pipe() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info.to_string().contains("Broken pipe") {
            std::process::exit(0);
        }
        default_hook(info);
    }));
}

/// On Windows a GUI-subsystem program has no console; command-line runs (`--status`, `--wrap`,
/// ...) write to the console they were started from. Elsewhere there is nothing to do.
#[cfg(windows)]
fn attach_to_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    // SAFETY: AttachConsole takes a plain process id and only changes this process's console.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_to_parent_console() {}
