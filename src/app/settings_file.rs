//! How the window saves its settings, decided without any window: what it may write to the
//! settings file, and what it writes. See [`SettingsFile::save`].

use crate::config::WindowConfig;
use crate::context::ConfigStore;
use crate::models::AppConfig;
use std::path::Path;

/// The settings file as this window knows it.
#[derive(Debug, Clone)]
pub(super) enum SettingsFile {
    /// The window may save. `base` is the settings as the file last said they were: what the
    /// window read at startup or at its last reload, or what its last save left there.
    /// A save reports only what changed since then, so what another window or a command
    /// saved in the meantime is not undone.
    Writable { base: Box<AppConfig> },
    /// The file was written by a newer SaveVault. Nothing this window holds may be merged
    /// onto it, so every save is refused and every job with it.
    Locked { reason: String },
}

/// Why the settings were not saved.
#[derive(Debug, thiserror::Error)]
pub(super) enum SettingsSaveError {
    /// The message already says what to do.
    #[error("{reason}")]
    Locked { reason: String },
    #[error("Failed to save settings: {0}")]
    Failed(anyhow::Error),
}

impl SettingsFile {
    /// What the window opens with, a message for the player if there is one, and how it may
    /// save.
    pub(super) fn from_window_config(
        loaded: WindowConfig,
    ) -> (AppConfig, Option<String>, Self) {
        match loaded {
            WindowConfig::Ready { config, notice } => {
                let base = Box::new(config.clone());
                (config, notice, Self::Writable { base })
            }
            WindowConfig::Locked { config, notice } => {
                let locked = Self::Locked {
                    reason: notice.clone(),
                };
                (config, Some(notice), locked)
            }
        }
    }

    /// Why nothing is saved and no job runs, when the file is from a newer SaveVault.
    pub(super) fn locked_reason(&self) -> Option<&str> {
        match self {
            Self::Locked { reason } => Some(reason),
            Self::Writable { .. } => None,
        }
    }

    /// The window now holds `fresh`, which is what the file says: later saves report only
    /// what changes after this.
    pub(super) fn reloaded(&mut self, fresh: &AppConfig) {
        if let Self::Writable { base } = self {
            **base = fresh.clone();
        }
    }

    /// Saves what `window` changed since the file was last read, onto the file as it is now,
    /// and returns the settings as saved: the window carries on with those.
    pub(super) fn save(
        &mut self,
        store: &dyn ConfigStore,
        path: &Path,
        window: &AppConfig,
    ) -> Result<AppConfig, SettingsSaveError> {
        let base = match self {
            Self::Writable { base } => base,
            Self::Locked { reason } => {
                return Err(SettingsSaveError::Locked {
                    reason: reason.clone(),
                });
            }
        };
        let saved = store
            .save_typed_edits(path, base, window)
            .map_err(SettingsSaveError::Failed)?;
        **base = saved.clone();
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{default_config, save_config};
    use crate::context::LiveConfigStore;
    use crate::models::{GameEntry, GameId, Provider};
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn game(name: &str) -> GameEntry {
        GameEntry {
            id: GameId::new(format!("steam:{}", name.to_lowercase())),
            name: name.to_string(),
            game_slug: name.to_lowercase(),
            provider: Provider::Steam,
            save_dir: PathBuf::from(format!("/saves/{name}")),
            enabled: true,
            ..Default::default()
        }
    }

    /// A settings file holding `games`, and the window that read it.
    fn window_on(dir: &TempDir, games: &[&str]) -> (PathBuf, AppConfig, SettingsFile) {
        let path = dir.path().join("config.json");
        let mut config = default_config();
        config.games = games.iter().map(|name| game(name)).collect();
        save_config(&path, &config).unwrap();
        let loaded = LiveConfigStore.load_for_window(&path);
        let (window, notice, file) = SettingsFile::from_window_config(loaded);
        assert_eq!(notice, None);
        (path, window, file)
    }

    /// What a command line job does: saves its own edits onto the file as it is.
    fn command_saves(path: &Path, change: impl Fn(&mut AppConfig)) {
        LiveConfigStore
            .update(path, &mut |config| change(config))
            .unwrap();
    }

    fn on_disk(path: &Path) -> AppConfig {
        LiveConfigStore.load(path).unwrap()
    }

    #[test]
    fn a_file_from_a_newer_version_is_never_written() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.json");
        let newer = format!(
            r#"{{"schema_version": {}}}"#,
            crate::models::CONFIG_SCHEMA_VERSION + 1
        );
        std::fs::write(&path, &newer).unwrap();
        let (mut window, notice, mut file) =
            SettingsFile::from_window_config(LiveConfigStore.load_for_window(&path));
        window.sync_enabled = true;

        let refused = file.save(&LiveConfigStore, &path, &window);

        let Err(SettingsSaveError::Locked { reason }) = refused else {
            panic!("a newer file must be refused, got {refused:?}");
        };
        assert_eq!(Some(reason.as_str()), notice.as_deref());
        assert_eq!(file.locked_reason(), notice.as_deref());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
        file.reloaded(&window);
        assert!(
            file.locked_reason().is_some(),
            "a reload does not unlock a newer file"
        );
    }

    #[test]
    fn a_settings_file_that_is_gone_is_saved_whole_with_the_games_the_window_holds() {
        let dir = TempDir::new().unwrap();
        let (path, mut window, mut file) = window_on(&dir, &["Alpha", "Beta"]);
        std::fs::remove_file(&path).unwrap();
        window.sync_enabled = true;

        let saved = file.save(&LiveConfigStore, &path, &window).unwrap();

        let ids = |config: &AppConfig| {
            config
                .games
                .iter()
                .map(|g| g.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&on_disk(&path)), ["Alpha", "Beta"]);
        assert_eq!(ids(&saved), ["Alpha", "Beta"], "the window keeps its games");
        assert!(on_disk(&path).sync_enabled);
    }

    #[test]
    fn a_normal_save_writes_only_what_the_window_changed() {
        let dir = TempDir::new().unwrap();
        let (path, mut window, mut file) = window_on(&dir, &["Alpha"]);
        command_saves(&path, |config| {
            config.games[0].last_sync_status = Some("Synced".into());
            config.games.push(game("Beta"));
        });
        window.sync_enabled = true;

        let saved = file.save(&LiveConfigStore, &path, &window).unwrap();

        let disk = on_disk(&path);
        assert!(disk.sync_enabled, "the window's edit lands");
        assert_eq!(disk.games.len(), 2, "the command's game stays");
        assert_eq!(disk.games[0].last_sync_status.as_deref(), Some("Synced"));
        assert_eq!(saved, disk, "the window carries on with what is on disk");
    }

    #[test]
    fn what_was_typed_in_the_window_wins_over_a_command_that_changed_the_same_field() {
        let dir = TempDir::new().unwrap();
        let (path, mut window, mut file) = window_on(&dir, &["Alpha"]);
        command_saves(&path, |config| {
            config.games[0].save_dir = PathBuf::from("/from/command");
            config.games[0].last_sync_status = Some("command's record".into());
        });
        window.games[0].save_dir = PathBuf::from("/typed/just/now");
        window.games[0].last_sync_status = Some("window's record".into());

        let saved = file.save(&LiveConfigStore, &path, &window).unwrap();

        let disk = on_disk(&path);
        assert_eq!(disk.games[0].save_dir, PathBuf::from("/typed/just/now"));
        assert_eq!(
            saved.games[0].save_dir,
            PathBuf::from("/typed/just/now"),
            "the value just typed does not revert in the window"
        );
        assert_eq!(
            disk.games[0].last_sync_status.as_deref(),
            Some("command's record"),
            "bookkeeping stays what the job that did the work recorded"
        );
    }

    #[test]
    fn after_a_save_the_next_one_does_not_repeat_what_the_first_one_wrote() {
        let dir = TempDir::new().unwrap();
        let (path, mut window, mut file) = window_on(&dir, &["Alpha"]);
        window.sync_enabled = true;
        window = file.save(&LiveConfigStore, &path, &window).unwrap();
        command_saves(&path, |config| config.sync_enabled = false);
        window.games[0].enabled = false;

        let saved = file.save(&LiveConfigStore, &path, &window).unwrap();

        assert!(
            !on_disk(&path).sync_enabled,
            "the command's later answer stays: only the new edit is sent"
        );
        assert!(!on_disk(&path).games[0].enabled);
        assert!(!saved.sync_enabled);
    }

    #[test]
    fn after_a_reload_a_game_a_command_removed_later_is_not_brought_back() {
        let dir = TempDir::new().unwrap();
        let (path, _, mut file) = window_on(&dir, &["Alpha"]);
        command_saves(&path, |config| config.games.push(game("Beta")));
        // The window notices the file changed and takes it over.
        let mut window = on_disk(&path);
        file.reloaded(&window);
        command_saves(&path, |config| config.games.retain(|g| g.name != "Beta"));
        window.sync_enabled = true;

        file.save(&LiveConfigStore, &path, &window).unwrap();

        let names: Vec<_> = on_disk(&path).games.into_iter().map(|g| g.name).collect();
        assert_eq!(names, ["Alpha"]);
    }
}
