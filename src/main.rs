// Double-clicking SaveVault.exe must not open a console window behind the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use save_game_manager::cli::{self, CliError, Next};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        attach_to_parent_console();
        exit_quietly_on_broken_pipe();
    }
    let plain_diag = cli::should_use_plain_diagnostics(&args);
    match cli::run(args) {
        Ok(Next::OpenDesktopApp(start_window, resolved)) => {
            let launch = save_game_manager::app::GuiLaunchOptions::from_env();
            let config_store: std::sync::Arc<
                dyn save_game_manager::context::ConfigStore,
            > = if launch.capture.is_some() {
                std::sync::Arc::new(save_game_manager::context::ReadOnlyConfigStore)
            } else {
                std::sync::Arc::new(save_game_manager::context::LiveConfigStore)
            };
            let ctx = match save_game_manager::context::AppContext::builder()
                .paths(resolved)
                .config_store(config_store)
                .build()
            {
                Ok(ctx) => ctx,
                Err(err) => {
                    render_cli_error(CliError::Runtime(err.into()), plain_diag);
                    return ExitCode::from(1);
                }
            };
            if let Err(err) = save_game_manager::app::run(ctx, start_window, launch) {
                render_cli_error(CliError::Runtime(err.into()), plain_diag);
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Ok(Next::Exit(exit)) => ExitCode::from(exit.code_u8()),
        Err(err) => {
            let code = err.exit_code();
            render_cli_error(err, plain_diag);
            ExitCode::from(code)
        }
    }
}

fn render_cli_error(err: CliError, plain: bool) {
    if plain {
        eprintln!("error: {err}");
    } else {
        eprintln!("{:?}", miette::Report::new(err));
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
    #[allow(unsafe_code)]
    // SAFETY: Standard Windows kernel32 FFI signature for AttachConsole.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    #[allow(unsafe_code)]
    // SAFETY: AttachConsole takes a plain process id and only changes this process's console.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_to_parent_console() {}
