//! End-to-end integration tests for version-aware save backups and checkpoints.

use save_game_manager::config::{default_config, load_config, save_config};
use save_game_manager::game_version::{
    mark_saves_written_by_installed, resolve_last_snapshot_on, version_mismatch,
};
use save_game_manager::git_ops::{Revision, SNAPSHOT_META_FILE};
use save_game_manager::models::{
    AppConfig, AuthMethod, GameEntry, GameId, GameVersion, Provider, RemoteMode,
    RemoteUrl, Secret, VersionKey, VersionSource, VersionTracking,
};
use save_game_manager::overwrite::RunningGames;
use save_game_manager::profiles::{ProfileStart, create_profile, switch_profile};
use save_game_manager::sync_engine::{
    SnapshotMeta, SyncOptions, compact_snapshot_history_before, delete_snapshot,
    list_snapshots, preview_restore, pull_cloud_catalog, read_snapshot_meta,
    rollback_game_to_commit, sync_games,
};
use save_game_manager::trial::{self, TrialOptions};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

fn bare_remote(root: &Path) -> PathBuf {
    let path = root.join("cloud.git");
    let out = Command::new("git")
        .args(["init", "--bare", "-b", "main"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    path
}

fn machine(root: &Path, name: &str, remote: Option<&Path>) -> AppConfig {
    let mut cfg = default_config();
    cfg.local_repo_path = root.join(name).join("data").join("repo");
    cfg.machine_name = name.to_string();
    cfg.auth = AuthMethod::PersonalAccessToken {
        token: Secret::default(),
        github_username: String::new(),
    };
    cfg.custom_remote_url = remote.map(|p| RemoteUrl::new(p.display().to_string()));
    cfg.sync_enabled = true;
    cfg
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn write_at(path: &Path, content: &str, unix_secs: u64) {
    write(path, content);
    let f = File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(unix_secs))
        .unwrap();
}

fn write_steam_acf(
    steam_root: &Path,
    app_id: &str,
    name: &str,
    build_id: &str,
    last_updated: i64,
    beta: Option<&str>,
) {
    let steamapps = steam_root.join("steamapps");
    fs::create_dir_all(steamapps.join("common").join(name)).unwrap();
    let user_cfg = beta
        .map(|b| format!("\t\"UserConfig\" {{ \"BetaKey\" \"{b}\" }}\n"))
        .unwrap_or_default();
    let acf = format!(
        "\"AppState\"\n{{\n\t\"appid\" \"{app_id}\"\n\t\"name\" \"{name}\"\n\t\"installdir\" \"{name}\"\n\t\"buildid\" \"{build_id}\"\n\t\"LastUpdated\" \"{last_updated}\"\n{user_cfg}}}\n"
    );
    fs::write(steamapps.join(format!("appmanifest_{app_id}.acf")), acf).unwrap();
}

fn tracked_steam_game(
    steam_root: &Path,
    save_dir: PathBuf,
    app_id: &str,
    name: &str,
    build_id: &str,
    last_updated: i64,
) -> GameEntry {
    write_steam_acf(steam_root, app_id, name, build_id, last_updated, None);
    let slug = name.to_lowercase().replace(' ', "_");
    GameEntry {
        id: GameId::new(format!("steam:{slug}")),
        name: name.to_string(),
        game_slug: slug,
        provider: Provider::Steam,
        app_id: Some(app_id.to_string()),
        install_dir: Some(steam_root.join("steamapps/common").join(name)),
        library_root: Some(steam_root.to_path_buf()),
        save_dir,
        enabled: true,
        version_tracking: VersionTracking::Auto,
        ..Default::default()
    }
}

fn sync_local(
    cfg: &mut AppConfig,
    id: &GameId,
) -> save_game_manager::sync_engine::SyncOutcome {
    sync_games(cfg, std::slice::from_ref(id), SyncOptions::default()).unwrap()
}

fn sync_remote(
    cfg: &mut AppConfig,
    id: &GameId,
) -> save_game_manager::sync_engine::SyncOutcome {
    sync_games(
        cfg,
        std::slice::from_ref(id),
        SyncOptions {
            remote: RemoteMode::PushAndPull,
            ..Default::default()
        },
    )
    .unwrap()
}

fn pause_past_one_second() -> chrono::DateTime<chrono::Utc> {
    std::thread::sleep(Duration::from_millis(1200));
    let now = chrono::Utc::now();
    std::thread::sleep(Duration::from_millis(1200));
    now
}

#[test]
fn every_snapshot_records_the_version_it_was_made_on() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "day1");
    let out = sync_local(&mut cfg, &id);
    let sha = out.committed_sha.expect("first snapshot");

    let meta = read_snapshot_meta(&cfg, &cfg.games[0], "", &Revision::new(&sha))
        .expect("snapshot meta");
    assert_eq!(
        meta.game_version.as_ref().map(|v| v.key.as_str()),
        Some("101")
    );

    let history = list_snapshots(&cfg, &id, "", 20).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].game_version.as_ref().map(|v| v.name.as_str()),
        Some("build 101")
    );
}

#[test]
fn an_update_pins_the_last_save_of_the_previous_version() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "s1");
    sync_local(&mut cfg, &id);
    write(&saves.join("world.sav"), "s2");
    let s2 = sync_local(&mut cfg, &id).committed_sha.unwrap();

    // Steam updates to build 102; no save changed on disk yet.
    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    let out = sync_local(&mut cfg, &id);
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("build 101") && n.contains("build 102")),
        "expected update note, got {:?}",
        out.notes
    );

    assert_eq!(cfg.version_checkpoints.len(), 1);
    let cp = &cfg.version_checkpoints[0];
    assert_eq!(cp.version.key, VersionKey::new("101"));
    assert_eq!(cp.commit_hash, s2);

    let history = list_snapshots(&cfg, &id, "", 20).unwrap();
    assert_eq!(history[0].checkpoint_of, Some(VersionKey::new("101")));
}

#[test]
fn unsaved_progress_is_backed_up_under_the_old_version_before_the_update_is_played() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write_at(&saves.join("world.sav"), "early", 1_700_000_100);
    sync_local(&mut cfg, &id);

    // Player kept playing on 101 without syncing, then Steam updated to 102 at 1_700_001_000.
    write_at(&saves.join("world.sav"), "late-101", 1_700_000_500);
    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);

    let out = sync_local(&mut cfg, &id);
    let late_sha = out.committed_sha.expect("pending 101 save backed up");
    let meta = read_snapshot_meta(&cfg, &cfg.games[0], "", &Revision::new(&late_sha))
        .expect("meta");
    assert_eq!(
        meta.game_version.as_ref().map(|v| v.key.as_str()),
        Some("101"),
        "pre-update save must stay tagged as 101"
    );

    assert_eq!(cfg.version_checkpoints.len(), 1);
    assert_eq!(cfg.version_checkpoints[0].commit_hash, late_sha);
    assert_eq!(
        cfg.version_checkpoints[0].version.key,
        VersionKey::new("101")
    );
}

#[test]
fn checkpoints_are_pinned_in_every_profile() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "main-101");
    let main_sha = sync_local(&mut cfg, &id).committed_sha.unwrap();

    let p2 =
        create_profile(&mut cfg, &id, "Hardcore", "", ProfileStart::Empty).unwrap();
    switch_profile(
        &mut cfg,
        &id,
        &p2,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    write(&saves.join("world.sav"), "hardcore-101");
    let p2_sha = sync_local(&mut cfg, &id).committed_sha.unwrap();

    switch_profile(
        &mut cfg,
        &id,
        "",
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    // Update to build 102 while Main is active; both profiles' last 101 saves are pinned.
    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    sync_local(&mut cfg, &id);

    let main_cp = cfg
        .version_checkpoints
        .iter()
        .find(|cp| cp.game_id == id && cp.profile_id.is_empty())
        .expect("main profile checkpoint");
    let p2_cp = cfg
        .version_checkpoints
        .iter()
        .find(|cp| cp.game_id == id && cp.profile_id == p2)
        .expect("secondary profile checkpoint");
    assert_eq!(main_cp.commit_hash, main_sha);
    assert_eq!(p2_cp.commit_hash, p2_sha);
}

#[test]
fn a_version_change_alone_does_not_create_a_snapshot() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "same-save");
    sync_local(&mut cfg, &id);
    assert_eq!(list_snapshots(&cfg, &id, "", 20).unwrap().len(), 1);

    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    let out = sync_local(&mut cfg, &id);
    assert!(out.committed_sha.is_none());
    assert!(out.uploaded.is_empty());
    assert_eq!(
        list_snapshots(&cfg, &id, "", 20).unwrap().len(),
        1,
        "version change without file changes must not add a game snapshot"
    );
}

#[test]
fn pinned_version_saves_survive_history_compaction() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "v101-early");
    sync_local(&mut cfg, &id);
    write(&saves.join("world.sav"), "v101-last");
    let last_101 = sync_local(&mut cfg, &id).committed_sha.unwrap();

    // Update to 102 and play two sessions before the compaction cutoff.
    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    sync_local(&mut cfg, &id);
    mark_saves_written_by_installed(&mut cfg.games[0]);
    write(&saves.join("world.sav"), "v102-old");
    sync_local(&mut cfg, &id);

    let cutoff = pause_past_one_second();
    write(&saves.join("world.sav"), "v102-new");
    sync_local(&mut cfg, &id);

    let summary =
        compact_snapshot_history_before(&mut cfg, cutoff, RemoteMode::LocalOnly)
            .unwrap()
            .expect("compaction ran");
    assert!(summary.removed_snapshots >= 1);

    let after = list_snapshots(&cfg, &id, "", 20).unwrap();
    assert!(
        after
            .iter()
            .any(|c| c.game_version.as_ref().is_some_and(|v| v.key == "101")
                && c.checkpoint_of == Some(VersionKey::new("101"))),
        "checkpoint for 101 must survive compaction; original was {last_101}, remaining={after:?}"
    );
}

#[test]
fn checkpoints_follow_snapshot_ids_after_compaction() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "a");
    sync_local(&mut cfg, &id);
    write(&saves.join("world.sav"), "b");
    let before_hash = sync_local(&mut cfg, &id).committed_sha.unwrap();

    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    sync_local(&mut cfg, &id);
    mark_saves_written_by_installed(&mut cfg.games[0]);
    write(&saves.join("world.sav"), "c");
    sync_local(&mut cfg, &id);

    let cutoff = pause_past_one_second();
    write(&saves.join("world.sav"), "d");
    sync_local(&mut cfg, &id);

    compact_snapshot_history_before(&mut cfg, cutoff, RemoteMode::LocalOnly).unwrap();
    let cp = cfg
        .version_checkpoints
        .iter()
        .find(|c| c.version.key == "101")
        .expect("checkpoint kept");
    assert_ne!(
        cp.commit_hash, before_hash,
        "hash was rewritten by compaction"
    );

    let rev = resolve_last_snapshot_on(&cfg, &id, "", "101").unwrap();
    assert_eq!(rev.as_str(), cp.commit_hash);
}

#[test]
fn restore_preview_warns_when_the_snapshot_is_from_another_version() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "from-101");
    let sha_101 = sync_local(&mut cfg, &id).committed_sha.unwrap();

    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    sync_local(&mut cfg, &id);

    let preview = preview_restore(&cfg, &id, &Revision::new(&sha_101)).unwrap();
    assert_eq!(
        preview.snapshot_version.as_ref().map(|v| v.key.as_str()),
        Some("101")
    );
    let mismatch = version_mismatch(
        preview.snapshot_version.as_ref(),
        cfg.games[0].version_state.installed.as_ref(),
    )
    .expect("mismatch reported");
    assert!(mismatch.summary().contains("build 101"));
    assert!(mismatch.summary().contains("build 102"));
}

#[test]
fn last_save_of_a_version_can_be_restored_by_name() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let mut game = GameEntry {
        id: GameId::new("other:alpha"),
        name: "Alpha".into(),
        game_slug: "alpha".into(),
        provider: Provider::Other,
        save_dir: tmp.path().join("saves"),
        enabled: true,
        version_tracking: VersionTracking::Manual,
        manual_version: Some("Alpha 0.7".into()),
        ..Default::default()
    };
    let id = game.id.clone();
    let saves = game.save_dir.clone();
    game.save_dir = saves.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "v0.7-save");
    sync_local(&mut cfg, &id);

    cfg.games[0].manual_version = Some("Alpha 0.8".into());
    sync_local(&mut cfg, &id);
    mark_saves_written_by_installed(&mut cfg.games[0]);
    write(&saves.join("world.sav"), "v0.8-save");
    sync_local(&mut cfg, &id);

    let rev = resolve_last_snapshot_on(&cfg, &id, "", "Alpha 0.7").unwrap();
    rollback_game_to_commit(
        &mut cfg,
        &id,
        &rev,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(saves.join("world.sav")).unwrap(),
        "v0.7-save"
    );
}

#[test]
fn cloud_saves_from_another_version_are_applied_with_a_warning() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());

    // PC A creates saves on build 200 and pushes.
    let mut pc_a = machine(tmp.path(), "pc_a", Some(&remote));
    let steam_a = tmp.path().join("steam_a");
    let saves_a = tmp.path().join("saves_a");
    let game_a = tracked_steam_game(
        &steam_a,
        saves_a.clone(),
        "100",
        "Alpha",
        "200",
        1_700_000_000,
    );
    let id = game_a.id.clone();
    pc_a.games.push(game_a);
    write(&saves_a.join("world.sav"), "from-200");
    sync_remote(&mut pc_a, &id);

    // PC B has build 150 installed and older saves, then pulls from cloud.
    let mut pc_b = machine(tmp.path(), "pc_b", Some(&remote));
    let steam_b = tmp.path().join("steam_b");
    let saves_b = tmp.path().join("saves_b");
    let game_b = tracked_steam_game(
        &steam_b,
        saves_b.clone(),
        "100",
        "Alpha",
        "150",
        1_700_000_000,
    );
    pc_b.games.push(game_b);

    let out = sync_remote(&mut pc_b, &id);
    assert_eq!(out.downloaded, vec![id.clone()]);
    assert_eq!(
        fs::read_to_string(saves_b.join("world.sav")).unwrap(),
        "from-200"
    );
    assert!(
        out.notes
            .iter()
            .any(|n| n.contains("build 200") && n.contains("build 150")),
        "expected cross-version warning note, got {:?}",
        out.notes
    );
}

#[test]
fn checkpoints_travel_to_another_pc_through_the_catalog() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());

    let mut pc_a = machine(tmp.path(), "pc_a", Some(&remote));
    let steam_a = tmp.path().join("steam_a");
    let saves_a = tmp.path().join("saves_a");
    let game_a = tracked_steam_game(
        &steam_a,
        saves_a.clone(),
        "100",
        "Alpha",
        "101",
        1_700_000_000,
    );
    let id = game_a.id.clone();
    pc_a.games.push(game_a);

    write(&saves_a.join("world.sav"), "save-101");
    let sha_101 = sync_remote(&mut pc_a, &id).committed_sha.unwrap();
    write_steam_acf(&steam_a, "100", "Alpha", "102", 1_700_001_000, None);
    sync_remote(&mut pc_a, &id);

    let mut pc_b = machine(tmp.path(), "pc_b", Some(&remote));
    let adopted = pull_cloud_catalog(&mut pc_b).unwrap();
    assert_eq!(adopted, vec![id.clone()]);
    assert_eq!(pc_b.games[0].version_tracking, VersionTracking::Auto);
    assert_eq!(pc_b.version_checkpoints.len(), 1);
    assert_eq!(pc_b.version_checkpoints[0].commit_hash, sha_101);
}

#[test]
fn deleting_a_pinned_snapshot_drops_its_checkpoint() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "s1");
    let sha_101 = sync_local(&mut cfg, &id).committed_sha.unwrap();
    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    sync_local(&mut cfg, &id);
    assert_eq!(cfg.version_checkpoints.len(), 1);

    mark_saves_written_by_installed(&mut cfg.games[0]);
    write(&saves.join("world.sav"), "s2");
    sync_local(&mut cfg, &id);

    delete_snapshot(
        &mut cfg,
        &id,
        "",
        &Revision::new(&sha_101),
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(cfg.version_checkpoints.is_empty());
}

#[test]
fn trial_neither_records_nor_pins_versions() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "101", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "snap-1");
    let sha_1 = sync_local(&mut cfg, &id).committed_sha.unwrap();
    write(&saves.join("world.sav"), "snap-2");
    sync_local(&mut cfg, &id);

    trial::start_trial(
        &mut cfg,
        &id,
        &Revision::new(&sha_1),
        TrialOptions {
            revert: save_game_manager::models::TrialRevert::Manual,
            track_changes: false,
            source_label: "snap-1".into(),
        },
    )
    .unwrap();

    // Update happens while trial is active: sync skips and does not pin.
    write_steam_acf(&steam, "100", "Alpha", "102", 1_700_001_000, None);
    let out = sync_local(&mut cfg, &id);
    assert!(out.committed_sha.is_none());
    assert!(cfg.version_checkpoints.is_empty());
}

#[test]
fn old_configs_and_snapshots_without_versions_still_load() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let legacy_json = serde_json::to_string_pretty(&default_config()).unwrap();
    assert!(!legacy_json.contains("version_checkpoints"));
    assert!(!legacy_json.contains("version_tracking"));
    save_config(&cfg_path, &default_config()).unwrap();

    let loaded = load_config(&cfg_path).unwrap();
    assert!(loaded.version_checkpoints.is_empty());

    let meta: SnapshotMeta = serde_json::from_str(r#"{"mods":null}"#).unwrap();
    assert!(meta.game_version.is_none());
    assert_eq!(SNAPSHOT_META_FILE, "@sgm_snapshot.json");
}

#[test]
fn rolling_back_game_version_pins_the_newer_version_checkpoint() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam = tmp.path().join("steam");
    let saves = tmp.path().join("saves");
    let game =
        tracked_steam_game(&steam, saves.clone(), "100", "Alpha", "102", 1_700_000_000);
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "on-beta-102");
    let sha_102 = sync_local(&mut cfg, &id).committed_sha.unwrap();

    // Opt out of Steam beta back down to build 101: treated as an update, pinning 102.
    write_steam_acf(&steam, "100", "Alpha", "101", 1_700_001_000, None);
    sync_local(&mut cfg, &id);

    assert_eq!(cfg.version_checkpoints.len(), 1);
    assert_eq!(
        cfg.version_checkpoints[0].version.key,
        VersionKey::new("102")
    );
    assert_eq!(cfg.version_checkpoints[0].commit_hash, sha_102);
}

#[test]
fn deleted_checkpoint_on_another_pc_is_filtered_out_on_catalog_adopt() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());

    let mut pc_a = machine(tmp.path(), "pc_a", Some(&remote));
    let steam_a = tmp.path().join("steam_a");
    let saves_a = tmp.path().join("saves_a");
    let game_a = tracked_steam_game(
        &steam_a,
        saves_a.clone(),
        "100",
        "Alpha",
        "101",
        1_700_000_000,
    );
    let id = game_a.id.clone();
    pc_a.games.push(game_a);

    write(&saves_a.join("world.sav"), "s1");
    sync_remote(&mut pc_a, &id);
    write_steam_acf(&steam_a, "100", "Alpha", "102", 1_700_001_000, None);
    sync_remote(&mut pc_a, &id);

    // Simulate stale checkpoint whose commit hash does not exist in git.
    let mut bogus_cp = pc_a.version_checkpoints[0].clone();
    bogus_cp.commit_hash = "0000000000000000000000000000000000000000".into();
    bogus_cp.version.key = VersionKey::new("999");
    pc_a.version_checkpoints.push(bogus_cp);
    save_game_manager::sync_engine::write_repo_metadata_manifest(&pc_a).unwrap();
    save_game_manager::git_ops::commit_all_if_changed(
        &pc_a.local_repo_path,
        "Add stale checkpoint",
    )
    .unwrap();
    save_game_manager::git_ops::push_to_remote_with_url(
        &pc_a.local_repo_path,
        &pc_a.auth,
        pc_a.custom_remote(),
    )
    .unwrap();

    let mut pc_b = machine(tmp.path(), "pc_b", Some(&remote));
    pull_cloud_catalog(&mut pc_b).unwrap();
    assert_eq!(pc_b.version_checkpoints.len(), 1);
    assert_eq!(
        pc_b.version_checkpoints[0].version.key,
        VersionKey::new("101")
    );
}

#[test]
fn same_display_name_with_different_build_ids_stays_distinct() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let gog_root = tmp.path().join("gog");
    let saves = tmp.path().join("saves");
    fs::create_dir_all(&gog_root).unwrap();
    fs::write(
        gog_root.join("installed.json"),
        r#"{"installed":[{"appName":"alpha","version":"3.0","buildId":"1001"}]}"#,
    )
    .unwrap();

    let game = GameEntry {
        id: GameId::new("gog:alpha"),
        name: "Alpha".into(),
        game_slug: "alpha".into(),
        provider: Provider::Gog,
        app_id: Some("alpha".into()),
        library_root: Some(gog_root.clone()),
        save_dir: saves.clone(),
        enabled: true,
        version_tracking: VersionTracking::Auto,
        ..Default::default()
    };
    let id = game.id.clone();
    cfg.games.push(game);

    write(&saves.join("world.sav"), "b1001");
    sync_local(&mut cfg, &id);

    // Hotfix keeps display version "3.0" while changing buildId to "1002".
    fs::write(
        gog_root.join("installed.json"),
        r#"{"installed":[{"appName":"alpha","version":"3.0","buildId":"1002"}]}"#,
    )
    .unwrap();
    sync_local(&mut cfg, &id);
    mark_saves_written_by_installed(&mut cfg.games[0]);
    write(&saves.join("world.sav"), "b1002");
    sync_local(&mut cfg, &id);

    assert_eq!(cfg.version_checkpoints.len(), 1);
    assert_eq!(
        cfg.version_checkpoints[0].version,
        GameVersion {
            key: VersionKey::new("1001"),
            name: "3.0".into(),
            source: VersionSource::HeroicGog,
        }
    );
    let history = list_snapshots(&cfg, &id, "", 20).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(
        history[0].game_version.as_ref().map(|v| v.key.as_str()),
        Some("1002")
    );
    assert_eq!(
        history[1].game_version.as_ref().map(|v| v.key.as_str()),
        Some("1001")
    );
}
