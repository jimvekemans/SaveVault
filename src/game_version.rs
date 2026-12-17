//! Version tracking policy: update observation, save attribution, checkpoints, and restore lookup.

use crate::detect::version::detect_installed_version_with_meta;
use crate::git_ops::{Revision, resolve_commit};
use crate::models::{
    AppConfig, CommitInfo, GameEntry, GameId, GameVersion, GameVersionState, Provider,
    VersionCheckpoint, VersionKey, VersionTracking,
};
use crate::sync_engine::{collect_root_files, list_snapshots};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

/// What changed about a game's installed version since SaveVault last checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionChange {
    Unchanged,
    FirstSeen(GameVersion),
    Updated { from: GameVersion, to: GameVersion },
}

/// Evidence used to decide whether live save files belong to the old or new version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveEvidence {
    GameRanSinceUpdate,
    NewestSaveAt(SystemTime),
    Unknown,
}

/// Warning metadata shown when a snapshot or incoming cloud save came from another version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionMismatch {
    pub snapshot: GameVersion,
    pub installed: GameVersion,
}

impl VersionMismatch {
    pub fn summary(&self) -> String {
        format!(
            "Made on {} — {} is installed. Early-access games often can't load saves from other versions.",
            self.snapshot.name, self.installed.name
        )
    }
}

/// Per-version aggregate for `--versions` and the Timeline summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionSummary {
    pub version: GameVersion,
    pub snapshot_count: usize,
    pub newest_commit: String,
    pub newest_short_hash: String,
    pub newest_timestamp: String,
    pub newest_unix_time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_commit: Option<String>,
}

/// Enabled library paths configured for `provider`.
pub fn provider_roots_for(config: &AppConfig, provider: Provider) -> Vec<PathBuf> {
    config
        .provider_libraries
        .iter()
        .filter(|lib| lib.enabled && lib.provider == provider)
        .flat_map(|lib| lib.library_paths.iter().cloned())
        .collect()
}

/// Checks `game`'s installed version without external library paths and updates `version_state`.
pub fn observe_installed_version(
    game: &mut GameEntry,
    now: DateTime<Utc>,
) -> VersionChange {
    observe_installed_version_with_roots(game, &[], now)
}

/// Checks `game`'s installed version and updates `game.version_state`.
///
/// On an update (`from` -> `to`), `version_state.saves_written_by` intentionally stays on `from`
/// until the game runs on `to` or a save file is modified after `installed_seen_at`.
pub fn observe_installed_version_with_roots(
    game: &mut GameEntry,
    provider_roots: &[PathBuf],
    now: DateTime<Utc>,
) -> VersionChange {
    if game.version_tracking == VersionTracking::Off {
        return VersionChange::Unchanged;
    }
    let Some(detected) = detect_installed_version_with_meta(game, provider_roots)
    else {
        return VersionChange::Unchanged;
    };
    let next = detected.version;
    let seen_at = detected.updated_at.unwrap_or(now);

    match game.version_state.installed.clone() {
        None => {
            game.version_state.installed = Some(next.clone());
            game.version_state.saves_written_by = Some(next.clone());
            game.version_state.installed_seen_at = Some(seen_at);
            VersionChange::FirstSeen(next)
        }
        Some(prev) if prev.key == next.key => {
            game.version_state.installed = Some(next.clone());
            game.version_state.saves_written_by.get_or_insert(next);
            VersionChange::Unchanged
        }
        Some(prev) => {
            if game.version_state.saves_written_by.is_none() {
                game.version_state.saves_written_by = Some(prev.clone());
            }
            game.version_state.installed = Some(next.clone());
            game.version_state.installed_seen_at = Some(seen_at);
            VersionChange::Updated {
                from: prev,
                to: next,
            }
        }
    }
}

/// Attributes the live save files to either the previously recorded writer or the installed build.
pub fn attribute_live_saves(
    state: &GameVersionState,
    evidence: SaveEvidence,
) -> Option<&GameVersion> {
    let installed = match state.installed.as_ref() {
        Some(inst) => inst,
        None => return state.saves_written_by.as_ref(),
    };
    let written = match state.saves_written_by.as_ref() {
        Some(w) => w,
        None => return Some(installed),
    };
    if written.key == installed.key {
        return Some(installed);
    }
    match evidence {
        SaveEvidence::GameRanSinceUpdate => Some(installed),
        SaveEvidence::NewestSaveAt(ts) => {
            let modified: DateTime<Utc> = ts.into();
            if state.installed_seen_at.is_some_and(|seen| modified > seen) {
                Some(installed)
            } else {
                Some(written)
            }
        }
        SaveEvidence::Unknown => Some(written),
    }
}

/// Records that live saves now belong to the currently installed build (called after a session ends).
pub fn mark_saves_written_by_installed(game: &mut GameEntry) {
    if game.version_tracking == VersionTracking::Off {
        return;
    }
    if let Some(installed) = game.version_state.installed.clone() {
        game.version_state.saves_written_by = Some(installed);
    }
}

/// Finds the newest `modified` timestamp across all active save roots for `game`.
pub fn newest_live_save_mtime(
    config: &AppConfig,
    game: &GameEntry,
) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;
    for root in game.active_roots() {
        let Ok(rels) = collect_root_files(
            &root,
            &game.exclude_globs,
            &config.global_exclude_globs,
        ) else {
            continue;
        };
        for rel in rels {
            let Ok(meta) = fs::metadata(root.path.join(&rel)) else {
                continue;
            };
            if let Ok(mtime) = meta.modified() {
                newest = Some(newest.map_or(mtime, |cur| cur.max(mtime)));
            }
        }
    }
    newest
}

/// Pins the newest snapshot tagged with `version` in every profile of `game_id`.
///
/// Returns only the newly inserted (or updated) checkpoints. Already-pinned commits are skipped.
pub fn pin_version_checkpoints(
    config: &mut AppConfig,
    game_id: &GameId,
    version: &GameVersion,
) -> Result<Vec<VersionCheckpoint>> {
    let game = config
        .games
        .iter()
        .find(|g| g.id == *game_id)
        .with_context(|| format!("Game '{game_id}' not found"))?
        .clone();

    let profiles: Vec<String> = std::iter::once(String::new())
        .chain(game.profiles.iter().map(|p| p.id.clone()))
        .collect();

    let mut added = Vec::new();
    let machine = (!config.machine_name.trim().is_empty())
        .then(|| config.machine_name.trim().to_string());

    for profile_id in profiles {
        let snapshots = list_snapshots(config, game_id, &profile_id, 500)?;
        let Some(latest) = snapshots.into_iter().find(|c| {
            c.game_version
                .as_ref()
                .is_some_and(|v| v.key == version.key)
        }) else {
            continue;
        };

        let already_pinned = config.version_checkpoints.iter().any(|cp| {
            cp.game_id == *game_id
                && cp.profile_id == profile_id
                && cp.version.key == version.key
                && hashes_match(&cp.commit_hash, &latest.commit_hash)
        });
        if already_pinned {
            continue;
        }

        config.version_checkpoints.retain(|cp| {
            !(cp.game_id == *game_id
                && cp.profile_id == profile_id
                && cp.version.key == version.key)
        });

        let checkpoint = VersionCheckpoint {
            game_id: game_id.clone(),
            profile_id,
            version: latest.game_version.unwrap_or_else(|| version.clone()),
            commit_hash: latest.commit_hash,
            pinned_at: Utc::now(),
            machine: machine.clone(),
        };
        config.version_checkpoints.push(checkpoint.clone());
        added.push(checkpoint);
    }

    Ok(added)
}

/// Resolves `--last-on <VERSION>` to a snapshot revision (checkpoint first, then newest matching snapshot).
pub fn resolve_last_snapshot_on(
    config: &AppConfig,
    game_id: &GameId,
    profile_id: &str,
    version_query: &str,
) -> Result<Revision> {
    let query = version_query.trim();
    if !query.is_empty() {
        let matching_cp = config
            .version_checkpoints
            .iter()
            .filter(|cp| cp.game_id == *game_id && cp.profile_id == profile_id)
            .filter(|cp| {
                resolve_commit(&config.local_repo_path, &cp.commit_hash).is_some()
            })
            .find(|cp| cp.version.key.as_str().eq_ignore_ascii_case(query))
            .or_else(|| {
                config
                    .version_checkpoints
                    .iter()
                    .filter(|cp| cp.game_id == *game_id && cp.profile_id == profile_id)
                    .filter(|cp| {
                        resolve_commit(&config.local_repo_path, &cp.commit_hash)
                            .is_some()
                    })
                    .find(|cp| cp.version.matches_query(query))
            });
        if let Some(cp) = matching_cp {
            return Ok(Revision::new(&cp.commit_hash));
        }
    }

    let snapshots = list_snapshots(config, game_id, profile_id, 1000)?;
    if !query.is_empty() {
        let by_key = snapshots.iter().find(|c| {
            c.game_version
                .as_ref()
                .is_some_and(|v| v.key.as_str().eq_ignore_ascii_case(query))
        });
        let by_query = by_key.or_else(|| {
            snapshots.iter().find(|c| {
                c.game_version
                    .as_ref()
                    .is_some_and(|v| v.matches_query(query))
            })
        });
        if let Some(commit) = by_query {
            return Ok(Revision::new(&commit.commit_hash));
        }
    }

    let known = summarize_versions(config, game_id, profile_id, &snapshots);
    if known.is_empty() {
        let tracking_off = config
            .games
            .iter()
            .find(|g| g.id == *game_id)
            .is_some_and(|g| g.version_tracking == VersionTracking::Off);
        if tracking_off {
            bail!(
                "No snapshots tagged with version '{query}' (version tracking is off for this game)."
            );
        }
        bail!(
            "No snapshots tagged with version '{query}'; no versions have been recorded yet."
        );
    }
    let list: Vec<String> = known
        .iter()
        .map(|s| {
            if s.version.key.as_str() == s.version.name {
                s.version.name.clone()
            } else {
                format!("{} ({})", s.version.name, s.version.key)
            }
        })
        .collect();
    bail!(
        "No snapshots found for version '{query}'. Known versions: {}",
        list.join(", ")
    );
}

/// Returns `Some` when `snapshot` and `installed` are both known and have different keys.
pub fn version_mismatch(
    snapshot: Option<&GameVersion>,
    installed: Option<&GameVersion>,
) -> Option<VersionMismatch> {
    let (Some(snap), Some(inst)) = (snapshot, installed) else {
        return None;
    };
    (snap.key != inst.key).then(|| VersionMismatch {
        snapshot: snap.clone(),
        installed: inst.clone(),
    })
}

/// Groups snapshots by version key, newest first, annotated with any pinned checkpoint commit.
pub fn summarize_versions(
    config: &AppConfig,
    game_id: &GameId,
    profile_id: &str,
    snapshots: &[CommitInfo],
) -> Vec<VersionSummary> {
    let checkpoints: HashMap<&VersionKey, &str> = config
        .version_checkpoints
        .iter()
        .filter(|cp| cp.game_id == *game_id && cp.profile_id == profile_id)
        .map(|cp| (&cp.version.key, cp.commit_hash.as_str()))
        .collect();

    let mut by_key: BTreeMap<VersionKey, VersionSummary> = BTreeMap::new();
    for c in snapshots {
        let Some(ver) = &c.game_version else {
            continue;
        };
        let entry = by_key
            .entry(ver.key.clone())
            .or_insert_with(|| VersionSummary {
                version: ver.clone(),
                snapshot_count: 0,
                newest_commit: c.commit_hash.clone(),
                newest_short_hash: c.short_hash.clone(),
                newest_timestamp: c.timestamp.clone(),
                newest_unix_time: c.unix_time,
                checkpoint_commit: checkpoints.get(&ver.key).map(|s| (*s).to_string()),
            });
        entry.snapshot_count += 1;
        if c.unix_time > entry.newest_unix_time {
            entry.version = ver.clone();
            entry.newest_commit = c.commit_hash.clone();
            entry.newest_short_hash = c.short_hash.clone();
            entry.newest_timestamp = c.timestamp.clone();
            entry.newest_unix_time = c.unix_time;
        }
    }

    let mut summaries: Vec<VersionSummary> = by_key.into_values().collect();
    summaries.sort_by(|a, b| {
        b.newest_unix_time
            .cmp(&a.newest_unix_time)
            .then_with(|| a.version.key.cmp(&b.version.key))
    });
    summaries
}

pub(crate) fn hashes_match(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Provider, VersionSource};
    use std::time::Duration;
    use tempfile::TempDir;

    fn ver(k: &str, name: &str) -> GameVersion {
        GameVersion {
            key: VersionKey::new(k),
            name: name.to_string(),
            source: VersionSource::SteamBuild,
        }
    }

    fn steam_game(
        root: &std::path::Path,
        build_id: &str,
        last_updated: i64,
    ) -> GameEntry {
        let steamapps = root.join("steamapps");
        let install = steamapps.join("common/Alpha");
        fs::create_dir_all(&install).unwrap();
        fs::write(
            steamapps.join("appmanifest_100.acf"),
            format!(
                "\"AppState\" {{ \"appid\" \"100\" \"name\" \"Alpha\" \"installdir\" \"Alpha\" \"buildid\" \"{build_id}\" \"LastUpdated\" \"{last_updated}\" }}"
            ),
        )
        .unwrap();
        GameEntry {
            id: GameId::new("steam:alpha"),
            name: "Alpha".into(),
            game_slug: "alpha".into(),
            provider: Provider::Steam,
            app_id: Some("100".into()),
            install_dir: Some(install),
            library_root: Some(root.to_path_buf()),
            version_tracking: VersionTracking::Auto,
            ..Default::default()
        }
    }

    #[test]
    fn live_saves_stay_with_the_old_version_until_the_game_runs_on_the_new_one() {
        let tmp = TempDir::new().unwrap();
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let t1 = DateTime::from_timestamp(1_700_001_000, 0).unwrap();
        let mut game = steam_game(tmp.path(), "101", t0.timestamp());

        assert_eq!(
            observe_installed_version(&mut game, t0),
            VersionChange::FirstSeen(ver("101", "build 101"))
        );

        // Steam updates the game to build 102 at t1, before the player launches it.
        game = steam_game_update(game, tmp.path(), "102", t1.timestamp());
        assert_eq!(
            observe_installed_version(&mut game, t1),
            VersionChange::Updated {
                from: ver("101", "build 101"),
                to: ver("102", "build 102"),
            }
        );

        let before_update = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_500);
        assert_eq!(
            attribute_live_saves(
                &game.version_state,
                SaveEvidence::NewestSaveAt(before_update)
            )
            .map(|v| v.key.as_str()),
            Some("101")
        );
        assert_eq!(
            attribute_live_saves(&game.version_state, SaveEvidence::Unknown)
                .map(|v| v.key.as_str()),
            Some("101")
        );
        assert_eq!(
            attribute_live_saves(&game.version_state, SaveEvidence::GameRanSinceUpdate)
                .map(|v| v.key.as_str()),
            Some("102")
        );

        mark_saves_written_by_installed(&mut game);
        assert_eq!(
            attribute_live_saves(&game.version_state, SaveEvidence::Unknown)
                .map(|v| v.key.as_str()),
            Some("102")
        );
    }

    fn steam_game_update(
        game: GameEntry,
        root: &std::path::Path,
        build_id: &str,
        last_updated: i64,
    ) -> GameEntry {
        fs::write(
            root.join("steamapps/appmanifest_100.acf"),
            format!(
                "\"AppState\" {{ \"appid\" \"100\" \"name\" \"Alpha\" \"installdir\" \"Alpha\" \"buildid\" \"{build_id}\" \"LastUpdated\" \"{last_updated}\" }}"
            ),
        )
        .unwrap();
        game
    }

    #[test]
    fn saves_newer_than_the_steam_update_belong_to_the_new_version() {
        let tmp = TempDir::new().unwrap();
        let t0 = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let t1 = DateTime::from_timestamp(1_700_001_000, 0).unwrap();
        let mut game = steam_game(tmp.path(), "101", t0.timestamp());
        observe_installed_version(&mut game, t0);

        steam_game_update(game.clone(), tmp.path(), "102", t1.timestamp());
        observe_installed_version(&mut game, t1);

        let after_update = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_001_200);
        assert_eq!(
            attribute_live_saves(
                &game.version_state,
                SaveEvidence::NewestSaveAt(after_update)
            )
            .map(|v| v.key.as_str()),
            Some("102")
        );
    }

    #[test]
    fn first_sighting_is_not_an_update() {
        let tmp = TempDir::new().unwrap();
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let mut game = steam_game(tmp.path(), "500", now.timestamp());

        let first = observe_installed_version(&mut game, now);
        assert_eq!(first, VersionChange::FirstSeen(ver("500", "build 500")));
        assert_eq!(
            game.version_state
                .saves_written_by
                .as_ref()
                .map(|v| v.key.as_str()),
            Some("500")
        );
        assert_eq!(
            observe_installed_version(&mut game, now),
            VersionChange::Unchanged
        );
    }

    #[test]
    fn tracking_off_observes_nothing() {
        let tmp = TempDir::new().unwrap();
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let mut game = steam_game(tmp.path(), "500", now.timestamp());
        game.version_tracking = VersionTracking::Off;

        assert_eq!(
            observe_installed_version(&mut game, now),
            VersionChange::Unchanged
        );
        assert!(game.version_state.is_empty());
    }
}
