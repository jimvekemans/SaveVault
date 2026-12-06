//! Multi-game Mouse & Keyboard (`evdev` -> `uinput`) bridge and playlist utility for RetroArch.

use save_game_manager::retroarch::ensure_playlist_item;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
#[cfg(target_os = "linux")]
use {
    save_game_manager::retroarch::default_kbm_profiles_path,
    std::sync::atomic::{AtomicBool, Ordering},
};

#[cfg(target_os = "linux")]
#[path = "../kbm/evdev.rs"]
mod evdev;

#[cfg(target_os = "linux")]
#[path = "../kbm/bridge.rs"]
mod bridge;

#[cfg(target_os = "linux")]
static SIGINT_RECEIVED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
extern "C" fn handle_signal(sig: libc::c_int) {
    if sig == libc::SIGINT {
        SIGINT_RECEIVED.store(true, Ordering::Relaxed);
    }
    bridge::STOP.store(true, Ordering::Relaxed);
}

#[derive(Debug, thiserror::Error, miette::Diagnostic)]
enum BridgeError {
    #[error("{0}")]
    #[diagnostic(
        code(savevault::bridge::usage),
        help("Run `retroarch-mkb-bridge --help` for usage.")
    )]
    Usage(String),
    #[cfg(target_os = "linux")]
    #[error("Bridge prerequisite check failed")]
    #[diagnostic(code(savevault::bridge::check_failed))]
    CheckFailed,
    #[error("{0:#}")]
    #[diagnostic(code(savevault::bridge::runtime))]
    Runtime(#[from] anyhow::Error),
    #[cfg(target_os = "linux")]
    #[error("Interrupted by SIGINT")]
    #[diagnostic(code(savevault::bridge::interrupted))]
    Interrupted,
}

impl BridgeError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            #[cfg(target_os = "linux")]
            Self::CheckFailed => 1,
            Self::Runtime(_) => 1,
            #[cfg(target_os = "linux")]
            Self::Interrupted => 130,
        }
    }
}

const HELP: &str = "\
retroarch-mkb-bridge - mouse-look bridge for RetroArch (mouse motion -> right analog stick)

USAGE:
    retroarch-mkb-bridge --attach [--wait-secs <n>] [--owner-pid <pid>] [--profiles <path>]
    retroarch-mkb-bridge --active [--game <id-or-rom>] [--profiles <path>]
    retroarch-mkb-bridge --check
    retroarch-mkb-bridge --self-test
    retroarch-mkb-bridge --print-udev-rule
    retroarch-mkb-bridge --ensure-playlist <lpl> <rom> <label> <core_path> <core_name> [db_name]

Modes:
    --attach            Wait (default 20 s) for RetroArch to run a game with a KBM profile, translate
                        while that RetroArch runs, then exit. SaveVault starts this for you.
                        With --owner-pid it also stops when that process (SaveVault) exits.
                        The virtual pad exists only while such a game is loaded.
    --watch             Old name for --attach (deprecated; prints a notice)
    --active            Translate immediately until interrupted (for testing)
    --check             Report whether /dev/uinput and a mouse are accessible; changes nothing
    --self-test         Create the virtual pad briefly and verify its axes and look math
    --print-udev-rule   Print the udev rule that grants the access --check looks for
    --ensure-playlist   Ensure a ROM item exists in a RetroArch JSON .lpl playlist
    -h, --help          Show this help

Exit codes: 0 success, 1 runtime or --check error, 2 invalid arguments, 130 interrupted.

The bridge reads mice only. It opens keyboards solely for profiles that enabled key combos.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    bridge_exit_code(&args)
}

fn bridge_exit_code(args: &[String]) -> ExitCode {
    match run_bridge_cli(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let code = err.exit_code();
            let silent_check = {
                #[cfg(target_os = "linux")]
                {
                    matches!(err, BridgeError::CheckFailed)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    false
                }
            };
            if !silent_check {
                let plain = !std::io::stderr().is_terminal()
                    || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
                if plain {
                    eprintln!("error: {err}");
                } else {
                    eprintln!("{:?}", miette::Report::new(err));
                }
            }
            ExitCode::from(code)
        }
    }
}

fn run_bridge_cli(args: &[String]) -> std::result::Result<(), BridgeError> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return Ok(());
    }

    if args.iter().any(|a| a == "--print-udev-rule") {
        print!("{}", save_game_manager::kbm::UDEV_RULE);
        return Ok(());
    }

    if args.iter().any(|a| a == "--ensure-playlist") {
        let rest: Vec<&String> =
            args.iter().filter(|a| *a != "--ensure-playlist").collect();
        if rest.len() < 5 {
            return Err(BridgeError::Usage(
                "Usage: --ensure-playlist <lpl_path> <rom_path> <label> <core_path> <core_name> [db_name]".to_string(),
            ));
        }
        ensure_playlist_item(
            &PathBuf::from(rest[0]),
            &PathBuf::from(rest[1]),
            rest[2],
            &PathBuf::from(rest[3]),
            rest[4],
            rest.get(5).map(|s| s.as_str()),
        )?;
        return Ok(());
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        Err(BridgeError::Runtime(anyhow::anyhow!(
            "retroarch-mkb-bridge is currently supported on Linux only."
        )))
    }

    #[cfg(target_os = "linux")]
    {
        use bridge::{print_check, run_bridge, self_test};

        if args.iter().any(|a| a == "--self-test") {
            self_test()?;
            return Ok(());
        }
        if args.iter().any(|a| a == "--check") {
            if !print_check() {
                return Err(BridgeError::CheckFailed);
            }
            return Ok(());
        }

        let options = parse_bridge_args(args)?;

        #[allow(unsafe_code)]
        // SAFETY: `handle_signal` only stores to atomics, which is async-signal-safe.
        unsafe {
            libc::signal(
                libc::SIGINT,
                handle_signal as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGTERM,
                handle_signal as *const () as libc::sighandler_t,
            );
        }

        run_bridge(options.mode, &options.profiles_path, options.owner_pid)?;
        if SIGINT_RECEIVED.load(Ordering::Relaxed) {
            return Err(BridgeError::Interrupted);
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
struct BridgeOptions {
    mode: bridge::BridgeMode,
    profiles_path: PathBuf,
    owner_pid: Option<u32>,
}

#[cfg(target_os = "linux")]
fn parse_bridge_args(
    args: &[String],
) -> std::result::Result<BridgeOptions, BridgeError> {
    let mut attach = true;
    let mut wait_secs: u64 = 20;
    let mut game_filter: Option<String> = None;
    let mut profiles_path = default_kbm_profiles_path();
    let mut owner_pid: Option<u32> = None;
    let mut values = args.iter();
    while let Some(flag) = values.next() {
        match flag.as_str() {
            "--attach" => attach = true,
            "--watch" => {
                eprintln!(
                    "retroarch-mkb-bridge: --watch is deprecated and now means --attach; use --attach."
                );
                attach = true;
            }
            "--active" => attach = false,
            "--game" => {
                let value = values.next().ok_or_else(|| {
                    BridgeError::Usage("--game requires a game id or ROM name".into())
                })?;
                game_filter = Some(value.clone());
                attach = false;
            }
            "--wait-secs" => {
                wait_secs =
                    values.next().and_then(|v| v.parse().ok()).ok_or_else(|| {
                        BridgeError::Usage(
                            "--wait-secs requires a number of seconds".into(),
                        )
                    })?;
            }
            "--owner-pid" => {
                owner_pid = Some(
                    values.next().and_then(|v| v.parse().ok()).ok_or_else(|| {
                        BridgeError::Usage("--owner-pid requires a process id".into())
                    })?,
                );
            }
            "--profiles" => {
                let value = values.next().ok_or_else(|| {
                    BridgeError::Usage("--profiles requires a JSON file path".into())
                })?;
                profiles_path = PathBuf::from(value);
            }
            other => {
                return Err(BridgeError::Usage(format!("Unknown argument: {other}")));
            }
        }
    }
    let mode = if attach {
        bridge::BridgeMode::Attach {
            wait: std::time::Duration::from_secs(wait_secs),
        }
    } else {
        bridge::BridgeMode::Manual(game_filter)
    };
    Ok(BridgeOptions {
        mode,
        profiles_path,
        owner_pid,
    })
}

#[cfg(test)]
mod tests {
    use super::HELP;

    #[test]
    fn every_flag_is_in_help() {
        let flags = include_str!("retroarch_mkb_bridge.rs")
            .split("\"--")
            .skip(1)
            .map(|after| {
                after
                    .chars()
                    .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                    .collect::<String>()
            })
            .filter(|name| !name.is_empty());
        for name in flags {
            assert!(
                HELP.contains(&format!("--{name}")),
                "--{name} is accepted but missing from --help"
            );
        }
    }

    #[test]
    fn help_flag_returns_exit_code_zero() {
        let code = super::bridge_exit_code(&["--help".to_string()]);
        assert_eq!(code, std::process::ExitCode::SUCCESS);
    }

    #[test]
    fn missing_ensure_playlist_args_returns_exit_code_two() {
        let code = super::bridge_exit_code(&["--ensure-playlist".to_string()]);
        assert_eq!(code, std::process::ExitCode::from(2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unknown_bridge_argument_returns_exit_code_two() {
        let bogus = format!("--{}", "unknown-bridge-flag");
        let code = super::bridge_exit_code(&[bogus]);
        assert_eq!(code, std::process::ExitCode::from(2));
    }
}
