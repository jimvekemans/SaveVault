//! RetroArch process detection, command-line parsing, game launching, and KBM bridge spawning.

use crate::models::{AppConfig, GameEntry};
use crate::retroarch::cfg::apply_kbm_profile_to_retroarch;
use crate::retroarch::registry::{
    kbm_profiles_path_for, write_kbm_profiles_registry_at,
};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Splits a user-configured command line into executable and arguments, honoring quotes and escapes.
pub fn split_command_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => {
                if let Some(&next) = chars.peek()
                    && (next == '"' || next == '\\')
                {
                    cur.push(next);
                    chars.next();
                } else {
                    cur.push('\\');
                }
            }
            Some(_) => cur.push(c),
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_word = true;
                }
                '\\' => {
                    in_word = true;
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                _ => {
                    cur.push(c);
                    in_word = true;
                }
            },
        }
    }
    if in_word || !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Returns true if an executable path/name refers to RetroArch (native, Flatpak, or AppImage)
/// while excluding `retroarch-mkb-bridge`.
pub fn is_retroarch_executable_name(arg: &str) -> bool {
    let base = arg
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if base.is_empty() || base.contains("mkb-bridge") || base.contains("mkb_bridge") {
        return false;
    }
    base == "retroarch"
        || base == "retroarch.exe"
        || base.starts_with("retroarch-")
        || base.starts_with("retroarch.")
        || base == "org.libretro.retroarch"
}

/// Locates `retroarch-mkb-bridge` next to the current executable, in `~/.local/bin`, or on `$PATH`.
pub fn find_mkb_bridge_binary() -> Option<PathBuf> {
    let bin_name = format!("retroarch-mkb-bridge{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(&bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local/bin").join(&bin_name);
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(&bin_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn is_mkb_bridge_daemon_running() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let pid_str = entry.file_name();
        if !pid_str
            .to_string_lossy()
            .chars()
            .all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let comm =
            std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        if comm.trim().starts_with("retroarch-mkb") {
            return true;
        }
    }
    false
}

/// Waits for a detached child on a parked thread so it never lingers as a zombie.
fn reap_in_background(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name("savevault-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// How long a bridge started by SaveVault may outlive this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeLifetime {
    /// The desktop app: closing SaveVault always removes its virtual pad.
    EndsWithThisProcess,
    /// One-shot CLI commands such as `--launch`, which exit long before the game does.
    EndsWithRetroArch,
}

/// Starts `retroarch-mkb-bridge --attach` for the RetroArch game that is running or about to
/// start. The bridge exits on its own when RetroArch does (or after a short wait if no KBM game
/// shows up), so nothing is left running in the background.
///
/// With `BridgeLifetime::EndsWithThisProcess` the bridge also stops when this process exits.
pub fn ensure_mkb_bridge_running(profiles_path: &Path, lifetime: BridgeLifetime) {
    #[cfg(target_os = "linux")]
    {
        if is_mkb_bridge_daemon_running() {
            return;
        }
        if let Some(bin) = find_mkb_bridge_binary() {
            let mut cmd = Command::new(bin);
            cmd.arg("--attach").arg("--profiles").arg(profiles_path);
            if lifetime == BridgeLifetime::EndsWithThisProcess {
                cmd.arg("--owner-pid").arg(std::process::id().to_string());
            }
            if let Ok(child) = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                reap_in_background(child);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (profiles_path, lifetime);
}

/// What the bridge needs from the system, as reported by `retroarch-mkb-bridge --check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeSetup {
    /// Mouse look will work. `keyboards_readable` matters only for the key-combo opt-in.
    Ready { keyboards_readable: bool },
    /// Something is missing; the string says what, in words meant for the user.
    NeedsSetup(String),
    /// Not Linux, or the bridge binary is not installed next to SaveVault.
    Unavailable(String),
}

/// Parses the `key=value` report printed by `retroarch-mkb-bridge --check`.
pub fn parse_bridge_check(report: &str) -> BridgeSetup {
    let get = |key: &str| {
        report
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(str::trim)
    };
    let count = |key: &str| get(key).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    match get("uinput") {
        Some("ok") => {}
        Some(other) => {
            return BridgeSetup::NeedsSetup(format!(
                "SaveVault may not create its virtual pad (/dev/uinput: {}).",
                other.trim_start_matches("error:").trim()
            ));
        }
        None => {
            return BridgeSetup::Unavailable(
                "The bridge did not report its status.".to_string(),
            );
        }
    }
    if count("mice_readable") == 0 {
        return BridgeSetup::NeedsSetup(if count("mice_denied") > 0 {
            "SaveVault may not read mouse motion yet.".to_string()
        } else {
            "No mouse was found.".to_string()
        });
    }
    BridgeSetup::Ready {
        keyboards_readable: count("keyboards_readable") > 0,
    }
}

/// Asks the bridge whether this user can run it. Fast, creates no device, reads no input.
pub fn check_bridge_setup() -> BridgeSetup {
    if !cfg!(target_os = "linux") {
        return BridgeSetup::Unavailable("Mouse look needs Linux.".to_string());
    }
    let Some(bin) = find_mkb_bridge_binary() else {
        return BridgeSetup::Unavailable(
            "retroarch-mkb-bridge was not found next to SaveVault or on PATH."
                .to_string(),
        );
    };
    match Command::new(bin)
        .arg("--check")
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => parse_bridge_check(&String::from_utf8_lossy(&out.stdout)),
        Err(err) => BridgeSetup::Unavailable(format!(
            "Could not run retroarch-mkb-bridge: {err}"
        )),
    }
}

/// The one-time command that installs the bridge's udev rule. It asks this SaveVault binary for
/// the rule text, so it works the same from an AppImage and from a system install.
pub fn udev_install_commands() -> String {
    // From an AppImage the mount point changes on every launch, so name the AppImage itself.
    let exe = std::env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| std::env::current_exe().ok())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "save_game_manager".to_string());
    format!(
        "\"{exe}\" --print-udev-rule | sudo tee /etc/udev/rules.d/{file} >/dev/null && \
         sudo udevadm control --reload-rules && \
         sudo udevadm trigger --subsystem-match=misc --subsystem-match=input",
        file = crate::kbm::UDEV_RULE_FILE
    )
}

/// Launches `game` in RetroArch using `config.retroarch_binary` (`<cmd...> -L <core_path> <rom_path>`),
/// updating per-game `.cfg`/`.opt` overrides and starting `retroarch-mkb-bridge` when KBM is enabled.
pub fn launch_retroarch_game(
    config_path: &Path,
    config: &AppConfig,
    game: &GameEntry,
    bridge_lifetime: BridgeLifetime,
) -> Result<u32> {
    let meta = game
        .retroarch
        .as_ref()
        .context("This game is not configured for RetroArch launching.")?;
    if !meta.rom_path.is_file() {
        bail!("ROM file not found: {}", meta.rom_path.display());
    }
    if !meta.core_path.is_file() {
        bail!("Libretro core not found: {}", meta.core_path.display());
    }

    let _ = apply_kbm_profile_to_retroarch(game)?;
    if meta.kbm_enabled {
        let reg_path = kbm_profiles_path_for(config_path);
        write_kbm_profiles_registry_at(&reg_path, config)?;
        ensure_mkb_bridge_running(&reg_path, bridge_lifetime);
    }

    let mut words = split_command_words(&config.retroarch_binary);
    if words.is_empty() {
        words.push("retroarch".to_string());
    }
    let child = Command::new(&words[0])
        .args(&words[1..])
        .arg("-L")
        .arg(&meta.core_path)
        .arg(&meta.rom_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| {
            format!("Failed to launch RetroArch command '{}'", words.join(" "))
        })?;
    let pid = child.id();
    reap_in_background(child);
    Ok(pid)
}
