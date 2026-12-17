//! RetroArch configuration parsing, core/directory resolution, and atomic per-game
//! `.cfg` / `.opt` override management.

use crate::files::{
    read_text_if_present, replace_file_keeping_link, validate_file_name,
};
use crate::kbm::keys::{
    KbmAction, KbmProfile, RetroArchHotkey, binding_to_retroarch_cfg,
};
use crate::kbm::mapping::hotkey_virtual_btn_index;
use crate::kbm::{VIRTUAL_DEVICE_NAME, VIRTUAL_PRODUCT_ID, VIRTUAL_VENDOR_ID};
use crate::models::{GameEntry, Platform};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

const BEGIN_OVERRIDE_MARKER: &str = "# --- BEGIN SAVEVAULT KBM OVERRIDE ---";
const END_OVERRIDE_MARKER: &str = "# --- END SAVEVAULT KBM OVERRIDE ---";
const SAVEVAULT_PREV_AXIS_SCALE_PREFIX: &str = "# savevault_prev_pcsx2_axis_scale1 = ";

/// Maps a controller action to RetroArch's `input_player1_<suffix>` key suffix.
pub fn action_retroarch_cfg_suffix(action: KbmAction) -> &'static str {
    match action {
        KbmAction::MoveUp => "l_y_minus",
        KbmAction::MoveDown => "l_y_plus",
        KbmAction::MoveLeft => "l_x_minus",
        KbmAction::MoveRight => "l_x_plus",
        KbmAction::FireR1 => "r",
        KbmAction::AimL1 => "l",
        KbmAction::GrenadeR2 => "r2",
        KbmAction::CrouchL2 => "l2",
        KbmAction::CrossB => "b",
        KbmAction::SquareY => "y",
        KbmAction::TriangleX => "x",
        KbmAction::CircleA => "a",
        KbmAction::SprintL3 => "l3",
        KbmAction::ZoomR3 => "r3",
        KbmAction::Select => "select",
        KbmAction::Start => "start",
        KbmAction::DpadUp => "up",
        KbmAction::DpadDown => "down",
        KbmAction::DpadLeft => "left",
        KbmAction::DpadRight => "right",
    }
}

/// Maps a hotkey function to RetroArch's `input_<key>` setting name (without `_btn`).
pub fn hotkey_retroarch_cfg_key(hotkey: RetroArchHotkey) -> &'static str {
    match hotkey {
        RetroArchHotkey::FastForwardHold => "input_hold_fast_forward",
        RetroArchHotkey::FastForwardToggle => "input_toggle_fast_forward",
        RetroArchHotkey::SlowMotionHold => "input_hold_slowmotion",
        RetroArchHotkey::SlowMotionToggle => "input_toggle_slowmotion",
        RetroArchHotkey::SaveState => "input_save_state",
        RetroArchHotkey::LoadState => "input_load_state",
        RetroArchHotkey::StateSlotPlus => "input_state_slot_increase",
        RetroArchHotkey::StateSlotMinus => "input_state_slot_decrease",
        RetroArchHotkey::MenuToggle => "input_menu_toggle",
        RetroArchHotkey::PauseToggle => "input_pause_toggle",
        RetroArchHotkey::MouseGrabToggle => "input_grab_mouse_toggle",
        RetroArchHotkey::Screenshot => "input_screenshot",
        RetroArchHotkey::AudioMute => "input_audio_mute",
        RetroArchHotkey::FpsToggle => "input_fps_toggle",
        RetroArchHotkey::ResetGame => "input_reset",
        RetroArchHotkey::ExitEmulator => "input_exit_emulator",
    }
}

/// Returns the host platform's default RetroArch configuration directory.
pub fn default_retroarch_config_dir() -> PathBuf {
    let mut candidates = Vec::new();
    match Platform::current() {
        Platform::Linux => {
            if let Some(cfg) = dirs::config_dir() {
                candidates.push(cfg.join("retroarch"));
            }
            if let Some(home) = dirs::home_dir() {
                candidates.push(
                    home.join(".var/app/org.libretro.RetroArch/config/retroarch"),
                );
            }
        }
        Platform::MacOs => {
            if let Some(home) = dirs::home_dir() {
                candidates.push(home.join("Library/Application Support/RetroArch"));
            }
        }
        Platform::Windows => {
            if let Some(roaming) = dirs::config_dir() {
                candidates.push(roaming.join("RetroArch"));
            }
            candidates.push(PathBuf::from(r"C:\RetroArch-Win64"));
        }
    }
    candidates
        .iter()
        .find(|p| p.exists())
        .cloned()
        .or_else(|| candidates.into_iter().next())
        .unwrap_or_else(|| PathBuf::from(".retroarch"))
}

/// Subset of `retroarch.cfg` settings relevant to core, save, and save-state resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetroArchConfig {
    pub libretro_directory: Option<PathBuf>,
    pub savefile_directory: Option<PathBuf>,
    pub savestate_directory: Option<PathBuf>,
    pub sort_savefiles_enable: Option<bool>,
    pub sort_savefiles_by_content_enable: Option<bool>,
    pub sort_savestates_enable: Option<bool>,
    pub sort_savestates_by_content_enable: Option<bool>,
    /// Save files go next to the ROM, whatever the folder settings say.
    pub savefiles_in_content_dir: Option<bool>,
    pub savestates_in_content_dir: Option<bool>,
}

fn unquote_cfg_val(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn expand_ra_path(val: &str, ra_root: &Path) -> Option<PathBuf> {
    let v = unquote_cfg_val(val).trim();
    if v.is_empty() || v.eq_ignore_ascii_case("default") || v == "nul" {
        return None;
    }
    if let Some(rest) = v.strip_prefix(":/").or_else(|| v.strip_prefix(":\\")) {
        return Some(ra_root.join(rest));
    }
    if v == "~" {
        return dirs::home_dir();
    }
    if let Some(rest) = v.strip_prefix("~/").or_else(|| v.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return Some(home.join(rest));
    }
    Some(PathBuf::from(v))
}

fn parse_ra_bool(val: &str) -> Option<bool> {
    match unquote_cfg_val(val).to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl RetroArchConfig {
    /// Parses `ra_root/retroarch.cfg`. Without the file RetroArch's defaults apply; a file
    /// that is there but cannot be read gives the defaults too, with a warning in the log
    /// (see [`Self::try_load`] to tell the two apart).
    pub fn load(ra_root: &Path) -> Self {
        Self::try_load(ra_root).unwrap_or_else(|err| {
            tracing::warn!("{err}; RetroArch's default folders are assumed");
            Self::default()
        })
    }

    /// Parses `ra_root/retroarch.cfg`; the defaults when there is no such file, an error when
    /// there is one that cannot be read.
    pub fn try_load(
        ra_root: &Path,
    ) -> Result<Self, crate::launchers::LauncherFileError> {
        let mut cfg = Self::default();
        let Some(raw) =
            crate::launchers::read_launcher_file(&ra_root.join("retroarch.cfg"))?
        else {
            return Ok(cfg);
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            match key {
                "libretro_directory" => {
                    cfg.libretro_directory = expand_ra_path(v, ra_root)
                }
                "savefile_directory" => {
                    cfg.savefile_directory = expand_ra_path(v, ra_root)
                }
                "savestate_directory" => {
                    cfg.savestate_directory = expand_ra_path(v, ra_root)
                }
                "sort_savefiles_enable" => cfg.sort_savefiles_enable = parse_ra_bool(v),
                "sort_savefiles_by_content_enable" => {
                    cfg.sort_savefiles_by_content_enable = parse_ra_bool(v);
                }
                "sort_savestates_enable" => {
                    cfg.sort_savestates_enable = parse_ra_bool(v)
                }
                "sort_savestates_by_content_enable" => {
                    cfg.sort_savestates_by_content_enable = parse_ra_bool(v);
                }
                "savefiles_in_content_dir" => {
                    cfg.savefiles_in_content_dir = parse_ra_bool(v)
                }
                "savestates_in_content_dir" => {
                    cfg.savestates_in_content_dir = parse_ra_bool(v)
                }
                _ => {}
            }
        }
        Ok(cfg)
    }

    fn resolve_dir(
        ra_root: &Path,
        configured_base: Option<&PathBuf>,
        default_sub: &str,
        core_name: &str,
        rom_path: &Path,
        sort_by_core: Option<bool>,
        sort_by_content: Option<bool>,
    ) -> PathBuf {
        let mut dir = configured_base
            .cloned()
            .unwrap_or_else(|| ra_root.join(default_sub));
        if sort_by_core != Some(false) && !core_name.is_empty() {
            dir = dir.join(core_name);
        }
        if sort_by_content == Some(true)
            && let Some(content_dir) = rom_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
        {
            dir = dir.join(content_dir);
        }
        dir
    }

    /// Resolves the RetroArch save directory for a core and ROM path.
    pub fn saves_dir_for(
        &self,
        ra_root: &Path,
        core_name: &str,
        rom_path: &Path,
    ) -> PathBuf {
        if self.savefiles_in_content_dir == Some(true)
            && let Some(rom_folder) = rom_path.parent()
        {
            return rom_folder.to_path_buf();
        }
        Self::resolve_dir(
            ra_root,
            self.savefile_directory.as_ref(),
            "saves",
            core_name,
            rom_path,
            self.sort_savefiles_enable,
            self.sort_savefiles_by_content_enable,
        )
    }

    /// Resolves the RetroArch save-state directory for a core and ROM path.
    pub fn states_dir_for(
        &self,
        ra_root: &Path,
        core_name: &str,
        rom_path: &Path,
    ) -> PathBuf {
        if self.savestates_in_content_dir == Some(true)
            && let Some(rom_folder) = rom_path.parent()
        {
            return rom_folder.to_path_buf();
        }
        Self::resolve_dir(
            ra_root,
            self.savestate_directory.as_ref(),
            "states",
            core_name,
            rom_path,
            self.sort_savestates_enable,
            self.sort_savestates_by_content_enable,
        )
    }
}

/// Candidate libretro core directories across Arch, Debian/Ubuntu, Fedora, Flatpak, macOS, and Windows.
pub fn core_search_directories(ra_root: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(root) = ra_root {
        let cfg = RetroArchConfig::load(root);
        if let Some(lib_dir) = cfg.libretro_directory {
            dirs.push(lib_dir);
        }
        dirs.push(root.join("cores"));
    }
    let default_ra = default_retroarch_config_dir();
    let default_cfg = RetroArchConfig::load(&default_ra);
    if let Some(lib_dir) = default_cfg.libretro_directory {
        dirs.push(lib_dir);
    }
    dirs.push(default_ra.join("cores"));

    match Platform::current() {
        Platform::Linux => {
            if let Some(home) = dirs::home_dir() {
                dirs.push(
                    home.join(".var/app/org.libretro.RetroArch/config/retroarch/cores"),
                );
                dirs.push(home.join(".config/retroarch/cores"));
            }
            for sys in [
                "/usr/lib/libretro",
                "/usr/lib64/libretro",
                "/usr/lib/x86_64-linux-gnu/libretro",
                "/usr/lib/aarch64-linux-gnu/libretro",
                "/usr/local/lib/libretro",
            ] {
                dirs.push(PathBuf::from(sys));
            }
        }
        Platform::MacOs => {
            if let Some(home) = dirs::home_dir() {
                dirs.push(home.join("Library/Application Support/RetroArch/cores"));
            }
        }
        Platform::Windows => {
            if let Some(roaming) = dirs::config_dir() {
                dirs.push(roaming.join("RetroArch/cores"));
            }
            dirs.push(PathBuf::from(r"C:\RetroArch-Win64\cores"));
        }
    }

    let mut deduped = Vec::new();
    for d in dirs {
        if !deduped.contains(&d) {
            deduped.push(d);
        }
    }
    deduped
}

/// Locates `<core_stem><DLL_SUFFIX>` across configured and standard RetroArch core directories.
pub fn find_core_library(ra_root: Option<&Path>, core_stem: &str) -> PathBuf {
    let filename = format!("{core_stem}{}", std::env::consts::DLL_SUFFIX);
    let candidates = core_search_directories(ra_root);
    for dir in &candidates {
        let candidate = dir.join(&filename);
        if candidate.is_file() {
            return candidate;
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| default_retroarch_config_dir().join("cores"))
        .join(filename)
}

fn rom_has_dir_component(rom_path: &Path, targets: &[&str]) -> bool {
    rom_path.parent().is_some_and(|parent| {
        parent.components().any(|c| {
            let s = c.as_os_str().to_string_lossy().to_ascii_lowercase();
            targets.iter().any(|t| s == *t)
        })
    })
}

/// The folder name RetroArch uses for a core, from the playlist's core name or the core's
/// file name. A name that is not a plain folder name (`../..`, one with a slash) is never
/// used: the playlist is not SaveVault's, and the name is joined to RetroArch's folders.
fn infer_generic_core_name(core_name_hint: Option<&str>, core_path: &Path) -> String {
    let from_hint = standardize_core_hint(core_name_hint).map(|hint| {
        let in_brackets = match (hint.rfind('('), hint.rfind(')')) {
            (Some(start), Some(end)) if end > start + 1 => hint[start + 1..end].trim(),
            _ => "",
        };
        if in_brackets.is_empty() {
            hint
        } else {
            in_brackets
        }
    });
    let from_file = core_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.trim_end_matches("_libretro"));
    [from_hint, from_file]
        .into_iter()
        .flatten()
        .find(|name| validate_file_name(name).is_ok())
        .unwrap_or("RetroArch")
        .to_string()
}

/// How a system is recognised from a playlist entry, and which RetroArch cores run it.
struct SystemRule {
    system: &'static str,
    /// Words in the playlist's core path or core name that mean this system.
    hint_words: &'static [&'static str],
    extensions: &'static [&'static str],
    /// ROM folder names (lower case) that mean this system.
    folder_names: &'static [&'static str],
    /// Most specific first; the last one is the default.
    cores: &'static [CoreRule],
}

/// One core: the folder RetroArch keeps its per-game settings in, and its library.
struct CoreRule {
    core_dir: &'static str,
    library: &'static str,
    /// Words in a core path that name this core (rather than its library in general).
    path_words: &'static [&'static str],
    /// Words in a core name that choose this core.
    name_words: &'static [&'static str],
}

const SYSTEM_RULES: &[SystemRule] = &[
    SystemRule {
        system: "Nintendo - Nintendo DS",
        hint_words: &["melonds", "desmume"],
        extensions: &["nds", "dsi", "ids"],
        folder_names: &[],
        cores: &[
            CoreRule {
                core_dir: "DeSmuME",
                library: "desmume_libretro",
                path_words: &["desmume"],
                name_words: &["desmume"],
            },
            CoreRule {
                core_dir: "melonDS DS",
                library: "melondsds_libretro",
                path_words: &["melonds"],
                name_words: &[],
            },
        ],
    },
    SystemRule {
        system: "Nintendo - Nintendo 3DS",
        hint_words: &["azahar", "citra"],
        extensions: &["3ds", "cci", "cxi", "3dsx"],
        folder_names: &[],
        cores: &[
            CoreRule {
                core_dir: "Citra",
                library: "citra_libretro",
                path_words: &["citra"],
                name_words: &["citra"],
            },
            CoreRule {
                core_dir: "Azahar",
                library: "azahar_libretro",
                path_words: &["azahar"],
                name_words: &[],
            },
        ],
    },
    SystemRule {
        system: "Sony - PlayStation 2",
        hint_words: &["pcsx2", "lrps2", "parallel ps2", "playstation 2"],
        extensions: &[],
        folder_names: &["ps2", "playstation 2", "pcsx2"],
        cores: &[
            CoreRule {
                core_dir: "LRPS2",
                library: "lrps2_libretro",
                path_words: &["lrps2"],
                name_words: &["lrps2"],
            },
            CoreRule {
                core_dir: "PCSX2",
                library: "pcsx2_libretro",
                path_words: &[],
                name_words: &["pcsx2"],
            },
            CoreRule {
                core_dir: "ParaLLEl PS2",
                library: "pcsx2_libretro",
                path_words: &[],
                name_words: &[],
            },
        ],
    },
];

impl SystemRule {
    fn recognises(&self, core_path: &str, core_name: &str, rom_path: &Path) -> bool {
        let hint = format!("{core_path} {core_name}").to_lowercase();
        let extension = rom_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        self.hint_words.iter().any(|word| hint.contains(word))
            || self.extensions.contains(&extension.as_str())
            || rom_has_dir_component(rom_path, self.folder_names)
    }

    /// The core a core path names; else, among the cores sharing that path's library (or all),
    /// the one the core name chooses; else the last of them.
    fn choose_core(&self, core_path: &str, core_name: &str) -> &CoreRule {
        let path = core_path.to_lowercase();
        let name = core_name.to_lowercase();
        if let Some(named_by_path) = self
            .cores
            .iter()
            .find(|c| c.path_words.iter().any(|w| path.contains(w)))
        {
            return named_by_path;
        }
        let library_of = |core: &CoreRule| core.library.trim_end_matches("_libretro");
        let same_library: Vec<&CoreRule> = self
            .cores
            .iter()
            .filter(|c| !path.is_empty() && path.contains(library_of(c)))
            .collect();
        let candidates = if same_library.is_empty() {
            self.cores.iter().collect()
        } else {
            same_library
        };
        candidates
            .iter()
            .find(|c| c.name_words.iter().any(|w| name.contains(w)))
            .or(candidates.last())
            .copied()
            .unwrap_or(&self.cores[0])
    }
}

/// A playlist's core path or name, or `None` when it is empty or RetroArch's "DETECT".
fn standardize_core_hint(hint: Option<&str>) -> Option<&str> {
    hint.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("DETECT"))
}

/// Maps a playlist's core path / core name and the ROM to `(core_library_path, core_dir_name,
/// system_name)` when the system is known ([`SYSTEM_RULES`]) or the playlist names a core.
pub fn resolve_core_for_rom_with_root(
    ra_root: Option<&Path>,
    core_path_hint: Option<&str>,
    core_name_hint: Option<&str>,
    rom_path: &Path,
) -> Option<(PathBuf, String, String)> {
    let core_path = standardize_core_hint(core_path_hint);
    let core_name = standardize_core_hint(core_name_hint);
    let (path_text, name_text) = (core_path.unwrap_or(""), core_name.unwrap_or(""));
    if let Some(rule) = SYSTEM_RULES
        .iter()
        .find(|r| r.recognises(path_text, name_text, rom_path))
    {
        let core = rule.choose_core(path_text, name_text);
        let library = core_path
            .map(PathBuf::from)
            .unwrap_or_else(|| find_core_library(ra_root, core.library));
        return Some((library, core.core_dir.to_string(), rule.system.to_string()));
    }
    let explicit_core = PathBuf::from(core_path?);
    let core_dir = infer_generic_core_name(core_name_hint, &explicit_core);
    let system = core_name
        .map(str::to_string)
        .unwrap_or_else(|| core_dir.clone());
    Some((explicit_core, core_dir, system))
}

/// Convenience wrapper for `resolve_core_for_rom_with_root(None, ...)`.
pub fn resolve_core_for_rom(
    core_path_hint: Option<&str>,
    core_name_hint: Option<&str>,
    rom_path: &Path,
) -> Option<(PathBuf, String, String)> {
    resolve_core_for_rom_with_root(None, core_path_hint, core_name_hint, rom_path)
}

/// Returns true when `cfg_path` contains SaveVault's KBM override marker block.
pub fn infer_kbm_from_existing_cfg(cfg_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(cfg_path) else {
        return false;
    };
    raw.lines().any(|line| line.trim() == BEGIN_OVERRIDE_MARKER)
}

/// Returns the RetroArch per-game override `.cfg` path for `game`.
pub fn game_override_cfg_path(game: &GameEntry) -> Option<PathBuf> {
    let meta = game.retroarch.as_ref()?;
    let ra_root = game
        .library_root
        .clone()
        .unwrap_or_else(default_retroarch_config_dir);
    let stem = meta
        .rom_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())?;
    Some(
        ra_root
            .join("config")
            .join(&meta.core_name)
            .join(format!("{stem}.cfg")),
    )
}

fn strip_savevault_override_block(raw: &str) -> Vec<String> {
    let mut kept = Vec::new();
    let mut inside_block = false;
    let mut inside_legacy = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == BEGIN_OVERRIDE_MARKER {
            inside_block = true;
            continue;
        }
        if trimmed == END_OVERRIDE_MARKER {
            inside_block = false;
            continue;
        }
        if !inside_block
            && !inside_legacy
            && trimmed.starts_with("input_auto_mouse_grab = ")
            && raw
                .contains("# Mouse & Keyboard Override Bindings (managed by SaveVault)")
        {
            inside_legacy = true;
            continue;
        }
        if inside_legacy {
            if trimmed == "input_netplay_player_chat = \"nul\"" {
                inside_legacy = false;
            }
            continue;
        }
        if !inside_block {
            kept.push(line.to_string());
        }
    }
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    kept
}

fn sync_opt_axis_scale(opt_path: &Path, force_100: bool) -> Result<()> {
    if !opt_path.is_file() {
        return Ok(());
    }
    let opt_raw = fs::read_to_string(opt_path).with_context(|| {
        format!("Failed to read core options {}", opt_path.display())
    })?;
    let mut saved_prev: Option<String> = None;
    for line in opt_raw.lines() {
        if let Some(rest) = line
            .trim_start()
            .strip_prefix(SAVEVAULT_PREV_AXIS_SCALE_PREFIX)
        {
            saved_prev = Some(rest.trim().to_string());
            break;
        }
    }

    let mut next_lines = Vec::new();
    let mut modified = false;

    if force_100 {
        let mut current_val: Option<String> = None;
        for line in opt_raw.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with(SAVEVAULT_PREV_AXIS_SCALE_PREFIX) {
                continue;
            }
            if trimmed.starts_with("pcsx2_axis_scale1")
                && let Some((_, val)) = trimmed.split_once('=')
            {
                let v = val.trim().to_string();
                current_val = Some(v.clone());
                if v != "\"100%\"" {
                    modified = true;
                    next_lines.push("pcsx2_axis_scale1 = \"100%\"".to_string());
                } else {
                    next_lines.push(line.to_string());
                }
            } else {
                next_lines.push(line.to_string());
            }
        }
        let backup_val = saved_prev.or_else(|| current_val.filter(|v| v != "\"100%\""));
        if let Some(prev) = backup_val {
            next_lines.insert(0, format!("{SAVEVAULT_PREV_AXIS_SCALE_PREFIX}{prev}"));
        }
    } else if let Some(prev) = saved_prev {
        modified = true;
        for line in opt_raw.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with(SAVEVAULT_PREV_AXIS_SCALE_PREFIX) {
                continue;
            }
            if trimmed.starts_with("pcsx2_axis_scale1") {
                next_lines.push(format!("pcsx2_axis_scale1 = {prev}"));
            } else {
                next_lines.push(line.to_string());
            }
        }
    }

    if modified {
        let out = format!("{}\n", next_lines.join("\n"));
        replace_file_keeping_link(opt_path, out.as_bytes())
            .with_context(|| format!("Failed to update {}", opt_path.display()))?;
    }
    Ok(())
}

/// How RetroArch's `udev`/`sdl2` joypad drivers number the virtual pad's right stick: axes are
/// indexed in `ABS_*` order and the pad exposes `ABS_X`, `ABS_Y`, `ABS_RX`, `ABS_RY`.
const RIGHT_STICK_AXIS_BINDS: [(&str, &str); 4] = [
    ("input_player1_r_x_plus_axis", "+2"),
    ("input_player1_r_x_minus_axis", "-2"),
    ("input_player1_r_y_plus_axis", "+3"),
    ("input_player1_r_y_minus_axis", "-3"),
];

/// RetroArch hotkeys SaveVault does not manage but whose default keys collide with common
/// in-game bindings (R, K, M, N, ...); unbound while the KBM override is active.
const COLLIDING_DEFAULT_HOTKEYS: [&str; 11] = [
    "input_frame_advance",
    "input_rewind",
    "input_shader_next",
    "input_shader_prev",
    "input_shader_toggle",
    "input_cheat_index_plus",
    "input_cheat_index_minus",
    "input_cheat_toggle",
    "input_desktop_menu_toggle",
    "input_netplay_game_watch",
    "input_netplay_player_chat",
];

/// First plain keyboard key and first mouse button among `bindings` (RetroArch accepts one of
/// each per function). Multi-key combos are skipped: RetroArch cannot bind them natively.
fn native_key_and_mouse(
    bindings: Option<&Vec<String>>,
) -> (Option<&'static str>, Option<&'static str>) {
    let mut key = None;
    let mut mouse = None;
    for binding in bindings.into_iter().flatten() {
        if binding.contains('+') {
            continue;
        }
        if let (is_mouse, Some(mapped)) = binding_to_retroarch_cfg(binding) {
            if is_mouse {
                mouse.get_or_insert(mapped);
            } else {
                key.get_or_insert(mapped);
            }
        }
    }
    (key, mouse)
}

/// The `(key, value)` settings SaveVault writes inside its fenced block for `profile`.
fn override_settings(profile: &KbmProfile) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut set =
        |key: &str, value: &str| out.push((key.to_string(), value.to_string()));

    set(
        "input_auto_mouse_grab",
        if profile.auto_mouse_grab {
            "true"
        } else {
            "false"
        },
    );
    set("input_player1_analog_dpad_mode", "0");
    set("menu_disable_right_analog", "true");

    // Mouse look: prefer the bridge's virtual pad on port 1 (RetroArch 1.17+; older versions
    // ignore these two keys) and bind its right stick explicitly, so no autoconfig file is needed.
    set("input_player1_device_reservation_type", "1");
    set(
        "input_player1_reserved_device",
        &format!(
            "{VIRTUAL_VENDOR_ID:04x}:{VIRTUAL_PRODUCT_ID:04x} {VIRTUAL_DEVICE_NAME}"
        ),
    );
    for (key, axis) in RIGHT_STICK_AXIS_BINDS {
        set(key, axis);
    }

    // In-game actions are always native RetroArch keyboard / mouse-button bindings.
    for &action in KbmAction::all() {
        let name = format!("input_player1_{}", action_retroarch_cfg_suffix(action));
        let (key, mouse) = native_key_and_mouse(profile.bindings.get(&action));
        set(&name, key.unwrap_or("nul"));
        if let Some(mouse) = mouse {
            set(&format!("{name}_mbtn"), mouse);
        }
    }

    set("input_enable_hotkey", "nul");
    if profile.capture_keyboard {
        // Opt-in: the bridge resolves hotkeys (including multi-key combos) and presses virtual
        // pad buttons 12..27; the raw keys are unbound so nothing fires twice.
        set("input_enable_hotkey_btn", "nul");
        for &hk in RetroArchHotkey::all() {
            let name = hotkey_retroarch_cfg_key(hk);
            set(name, "nul");
            set(
                &format!("{name}_btn"),
                &hotkey_virtual_btn_index(hk).to_string(),
            );
        }
    } else {
        // Default: hotkeys are plain RetroArch key bindings; the bridge never sees the keyboard.
        for &hk in RetroArchHotkey::all() {
            let name = hotkey_retroarch_cfg_key(hk);
            let (key, mouse) = native_key_and_mouse(profile.hotkeys.get(&hk));
            set(name, key.unwrap_or("nul"));
            if let Some(mouse) = mouse {
                set(&format!("{name}_mbtn"), mouse);
            }
        }
    }
    for name in COLLIDING_DEFAULT_HOTKEYS {
        set(name, "nul");
    }
    out
}

fn cfg_line_key(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    trimmed.split_once('=').map(|(key, _)| key.trim())
}

fn cfg_line_pair(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.trim().split_once('=')?;
    Some((key.trim(), unquote_cfg_val(value.trim())))
}

/// Every key SaveVault may write for any profile, in either hotkey mode.
fn managed_keys() -> std::collections::BTreeSet<String> {
    let mut keys = std::collections::BTreeSet::new();
    for capture_keyboard in [false, true] {
        let profile = KbmProfile {
            capture_keyboard,
            ..KbmProfile::default()
        };
        keys.extend(override_settings(&profile).into_iter().map(|(k, _)| k));
    }
    // `_mbtn` lines are only written when bound; they are still ours to replace.
    for &action in KbmAction::all() {
        keys.insert(format!(
            "input_player1_{}_mbtn",
            action_retroarch_cfg_suffix(action)
        ));
    }
    for &hk in RetroArchHotkey::all() {
        let name = hotkey_retroarch_cfg_key(hk);
        keys.insert(format!("{name}_mbtn"));
        keys.insert(format!("{name}_btn"));
    }
    keys
}

/// Atomically updates or removes SaveVault's fenced KBM override section in `<stem>.cfg` and
/// manages `pcsx2_axis_scale1` reversibly in sibling `<stem>.opt` files.
///
/// User lines outside SaveVault's `# --- BEGIN SAVEVAULT KBM OVERRIDE ---` block are kept, except
/// that while KBM is enabled SaveVault owns the keys it writes (a stale copy elsewhere in the
/// file would shadow the block). RetroArch drops comments when it re-saves an override from its
/// own menu, which removes the fence; the block is then recognised by its contents instead, so
/// re-applying never duplicates it and disabling still removes exactly the lines SaveVault wrote.
/// Disabling KBM never creates an empty `.cfg` file.
pub fn apply_kbm_profile_to_retroarch(game: &GameEntry) -> Result<Option<PathBuf>> {
    let Some(meta) = game.retroarch.as_ref() else {
        return Ok(None);
    };
    let Some(cfg_path) = game_override_cfg_path(game) else {
        return Ok(None);
    };

    let force_opt_100 = meta.kbm_enabled && meta.kbm_profile.aiming_overhaul_enabled;
    sync_opt_axis_scale(&cfg_path.with_extension("opt"), force_opt_100)?;

    let existing = read_text_if_present(&cfg_path).with_context(|| {
        format!(
            "RetroArch's settings for this game, {}, could not be read, so SaveVault left them as they are",
            cfg_path.display()
        )
    })?;
    let settings = override_settings(&meta.kbm_profile);

    if !meta.kbm_enabled {
        let Some(raw) = existing else {
            return Ok(None);
        };
        let had_fence = raw.lines().any(|l| l.trim() == BEGIN_OVERRIDE_MARKER);
        let mut remaining = strip_savevault_override_block(&raw);
        if !had_fence {
            // Fence lost: drop only lines identical to what SaveVault would have written.
            let ours: std::collections::BTreeSet<(String, String)> = [false, true]
                .into_iter()
                .flat_map(|capture_keyboard| {
                    override_settings(&KbmProfile {
                        capture_keyboard,
                        ..meta.kbm_profile.clone()
                    })
                })
                .collect();
            remaining.retain(|line| {
                cfg_line_pair(line).is_none_or(|(k, v)| {
                    !ours.contains(&(k.to_string(), v.to_string()))
                })
            });
        }
        while remaining.last().is_some_and(|l| l.trim().is_empty()) {
            remaining.pop();
        }
        if remaining == raw.lines().collect::<Vec<_>>() {
            return Ok(Some(cfg_path));
        }
        if remaining.iter().all(|l| l.trim().is_empty()) {
            let _ = fs::remove_file(&cfg_path);
            return Ok(None);
        }
        let rendered = format!("{}\n", remaining.join("\n"));
        replace_file_keeping_link(&cfg_path, rendered.as_bytes())
            .with_context(|| format!("Failed to write {}", cfg_path.display()))?;
        return Ok(Some(cfg_path));
    }

    if let Some(parent) = cfg_path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "Failed to create RetroArch override dir {}",
                parent.display()
            )
        })?;
    }

    let managed = managed_keys();
    let mut out: Vec<String> = existing
        .as_deref()
        .map(strip_savevault_override_block)
        .unwrap_or_default()
        .into_iter()
        .filter(|line| cfg_line_key(line).is_none_or(|key| !managed.contains(key)))
        .collect();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    if !out.is_empty() {
        out.push(String::new());
    }

    out.push(BEGIN_OVERRIDE_MARKER.to_string());
    out.extend(
        settings
            .iter()
            .map(|(key, value)| format!("{key} = \"{value}\"")),
    );
    out.push(END_OVERRIDE_MARKER.to_string());

    let rendered = format!("{}\n", out.join("\n"));
    if existing.as_deref() != Some(rendered.as_str()) {
        replace_file_keeping_link(&cfg_path, rendered.as_bytes())
            .with_context(|| format!("Failed to write {}", cfg_path.display()))?;
    }
    Ok(Some(cfg_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_distinct_core_directory_names_for_nds_3ds_and_ps2() {
        let (_, desmume, _) = resolve_core_for_rom(
            Some("/usr/lib/libretro/desmume_libretro.so"),
            Some("DeSmuME"),
            Path::new("/roms/nds/game.nds"),
        )
        .unwrap();
        assert_eq!(desmume, "DeSmuME");

        let (_, melonds, _) =
            resolve_core_for_rom(None, None, Path::new("/roms/nds/game.nds")).unwrap();
        assert_eq!(melonds, "melonDS DS");

        let (_, citra, _) = resolve_core_for_rom(
            Some("/usr/lib/libretro/citra_libretro.so"),
            Some("Citra"),
            Path::new("/roms/3ds/game.3ds"),
        )
        .unwrap();
        assert_eq!(citra, "Citra");

        let (_, azahar, _) =
            resolve_core_for_rom(None, None, Path::new("/roms/3ds/game.3ds")).unwrap();
        assert_eq!(azahar, "Azahar");

        let (_, lrps2, _) = resolve_core_for_rom(
            Some("/usr/lib/libretro/lrps2_libretro.so"),
            Some("LRPS2"),
            Path::new("/roms/ps2/game.iso"),
        )
        .unwrap();
        assert_eq!(lrps2, "LRPS2");

        let (_, pcsx2, _) = resolve_core_for_rom(
            Some("/usr/lib/libretro/pcsx2_libretro.so"),
            Some("PCSX2"),
            Path::new("/roms/ps2/game.iso"),
        )
        .unwrap();
        assert_eq!(pcsx2, "PCSX2");

        let (_, parallel, _) = resolve_core_for_rom(
            Some("/usr/lib/libretro/pcsx2_libretro.so"),
            None,
            Path::new("/roms/ps2/game.iso"),
        )
        .unwrap();
        assert_eq!(parallel, "ParaLLEl PS2");
    }

    #[test]
    fn core_library_path_outranks_core_name_and_systems_are_named() {
        let ps2_rom = Path::new("/roms/ps2/game.iso");
        let core = |path: Option<&str>, name: Option<&str>, rom: &Path| {
            resolve_core_for_rom(path, name, rom).unwrap()
        };
        // The pcsx2 library serves "PCSX2" and "ParaLLEl PS2", never LRPS2.
        assert_eq!(
            core(Some("/cores/pcsx2_libretro.so"), Some("LRPS2"), ps2_rom).1,
            "ParaLLEl PS2"
        );
        assert_eq!(core(None, Some("LRPS2"), ps2_rom).1, "LRPS2");
        assert_eq!(core(None, Some("PCSX2"), ps2_rom).1, "PCSX2");
        assert_eq!(core(None, None, ps2_rom).1, "ParaLLEl PS2");
        assert_eq!(core(None, None, ps2_rom).2, "Sony - PlayStation 2");
        assert_eq!(
            core(None, None, Path::new("/roms/game.nds")).2,
            "Nintendo - Nintendo DS"
        );
        assert_eq!(
            core(None, None, Path::new("/roms/game.cci")).2,
            "Nintendo - Nintendo 3DS"
        );
        // A core library given in the playlist is used as it is.
        assert_eq!(
            core(Some("/cores/lrps2_libretro.so"), None, ps2_rom).0,
            PathBuf::from("/cores/lrps2_libretro.so")
        );
        // Unknown systems keep the playlist's own core.
        let (library, core_dir, system) = core(
            Some("/cores/snes9x_libretro.so"),
            Some("Nintendo - SNES / SFC (Snes9x)"),
            Path::new("/roms/game.sfc"),
        );
        assert_eq!(library, PathBuf::from("/cores/snes9x_libretro.so"));
        assert_eq!(core_dir, "Snes9x");
        assert_eq!(system, "Nintendo - SNES / SFC (Snes9x)");
        assert!(
            resolve_core_for_rom(None, None, Path::new("/roms/game.sfc")).is_none()
        );
    }
}
