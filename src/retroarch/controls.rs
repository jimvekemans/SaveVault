//! Turning the optional mouse & keyboard controls on or off for every RetroArch game at once.

use crate::models::{AppConfig, GameEntry, MouseKeyboardControls};
use crate::retroarch::{
    apply_kbm_profile_to_retroarch, kbm_profiles_path_for, sync_kbm_registry_for_config,
};
use std::fs;
use std::path::Path;

/// A game whose RetroArch settings could not be brought in line with the switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlsFailure {
    pub game: String,
    pub reason: String,
}

/// What changing the switch did to RetroArch's per-game settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlsUpdate {
    /// Games that use mouse & keyboard controls and were updated.
    pub games: usize,
    pub failures: Vec<ControlsFailure>,
}

/// Brings RetroArch's files in line with `config.mouse_keyboard_controls`. On writes SaveVault's
/// lines back into the games that use the controls; off takes them out again and removes the
/// helper's profile file, so nothing SaveVault added is left behind. The players' choices stay in
/// `config`, ready for when the controls are turned on again.
pub fn update_retroarch_for_controls(
    config_path: &Path,
    config: &AppConfig,
) -> ControlsUpdate {
    let mut update = ControlsUpdate::default();
    for game in config.games.iter().filter(|g| uses_controls(g)) {
        let applied = apply_kbm_profile_to_retroarch(&as_switched(game, config));
        match applied {
            Ok(_) => update.games += 1,
            Err(err) => update.failures.push(ControlsFailure {
                game: game.name.clone(),
                reason: format!("{err:#}"),
            }),
        }
    }
    let registry = match config.mouse_keyboard_controls {
        MouseKeyboardControls::On => {
            sync_kbm_registry_for_config(config_path, config).map(|_| ())
        }
        MouseKeyboardControls::Off => {
            remove_if_present(&kbm_profiles_path_for(config_path))
        }
    };
    if let Err(err) = registry {
        update.failures.push(ControlsFailure {
            game: "All games".to_string(),
            reason: format!("{err:#}"),
        });
    }
    update
}

fn uses_controls(game: &GameEntry) -> bool {
    game.retroarch.as_ref().is_some_and(|meta| meta.kbm_enabled)
}

/// `game` as RetroArch should see it with the switch in its current position.
fn as_switched(game: &GameEntry, config: &AppConfig) -> GameEntry {
    let mut game = game.clone();
    if let Some(meta) = game.retroarch.as_mut() {
        meta.kbm_enabled &= config.mouse_keyboard_controls.is_on();
    }
    game
}

fn remove_if_present(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
        _ => Ok(()),
    }
}
