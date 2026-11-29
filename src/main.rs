use anyhow::Result;
use save_game_manager::cli::{self, Next};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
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
