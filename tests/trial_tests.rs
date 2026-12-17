//! Temporary trials: using a snapshot for a while, tracking what the game changes, and going
//! back to the saves that were live before.

use save_game_manager::config::default_config;
use save_game_manager::git_ops::Revision;
use save_game_manager::models::{
    AppConfig, AuthMethod, GameEntry, GameId, Provider, RemoteMode, RemoteUrl,
    SaveRoot, Secret, TrialRevert,
};
use save_game_manager::overwrite::RunningGames;
use save_game_manager::profiles::{ProfileStart, create_profile, switch_profile};
use save_game_manager::safety::list_safety_backups;
use save_game_manager::sync_engine::{
    SkipReason, SyncOptions, list_snapshots, rollback_game_to_commit, sync_games,
};
use save_game_manager::trial::{
    ChangeKind, RunningGuard, SettleScope, TrialEnd, TrialOptions, apply_checkpoint,
    checkpoint_to_new_profile, checkpoint_trial, end_trial, settle_on_startup,
    start_trial, sweep_ended_trials, trial_changes, trials_root,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ID: &str = "steam:trial_game";

fn id() -> GameId {
    GameId::new(ID)
}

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

fn machine_with_remote(root: &Path, name: &str, remote: Option<&Path>) -> AppConfig {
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

fn machine(root: &Path) -> AppConfig {
    machine_with_remote(root, "pc", None)
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn sync(cfg: &mut AppConfig) -> save_game_manager::sync_engine::SyncOutcome {
    sync_games(cfg, &[id()], SyncOptions::default()).unwrap()
}

fn opts(revert: TrialRevert, track: bool) -> TrialOptions {
    TrialOptions {
        revert,
        track_changes: track,
        source_label: "test snapshot".to_string(),
    }
}

/// A game with three snapshots: v1, v2, and v3. Returns (config, save dir, hashes oldest first).
fn setup(tmp: &Path) -> (AppConfig, PathBuf, Vec<String>) {
    let mut cfg = machine(tmp);
    let dir = tmp.join("saves");
    cfg.games.push(GameEntry {
        id: id(),
        name: "Trial Game".to_string(),
        game_slug: "trial_game".to_string(),
        provider: Provider::Steam,
        save_dir: dir.clone(),
        enabled: true,
        ..Default::default()
    });
    for (slot, extra) in [("v1", None), ("v2", Some("bonus.sav")), ("v3", None)] {
        write(&dir.join("slot1.sav"), slot);
        if let Some(extra) = extra {
            write(&dir.join(extra), "extra");
        }
        sync(&mut cfg);
    }
    let mut hashes: Vec<String> = list_snapshots(&cfg, &id(), "", 50)
        .unwrap()
        .into_iter()
        .map(|c| c.commit_hash)
        .collect();
    hashes.reverse();
    (cfg, dir, hashes)
}

fn commit_count(cfg: &AppConfig) -> usize {
    list_snapshots(cfg, &id(), "", 100).unwrap().len()
}

#[test]
fn trial_reverts_to_the_state_before_it_began() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    let snapshots_before = commit_count(&cfg);

    // Progress that was never backed up must survive the trial.
    write(&dir.join("slot1.sav"), "v4 unsaved");
    write(&dir.join("new.sav"), "only in v4");

    let n = start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    assert!(n >= 1);
    assert_eq!(read(&dir.join("slot1.sav")), "v1");
    assert!(
        !dir.join("new.sav").exists(),
        "files the snapshot lacks are removed"
    );
    assert!(!dir.join("bonus.sav").exists());
    assert!(cfg.games[0].trial.is_some());
    assert_eq!(
        commit_count(&cfg),
        snapshots_before + 1,
        "only the pre-trial backup of v4 was added"
    );

    // The game changes things during the trial.
    write(&dir.join("slot1.sav"), "v1 played");

    let report = end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(!report.kept);
    assert_eq!(read(&dir.join("slot1.sav")), "v4 unsaved");
    assert_eq!(read(&dir.join("new.sav")), "only in v4");
    assert_eq!(
        read(&dir.join("bonus.sav")),
        "extra",
        "files the trial removed are back"
    );
    assert!(cfg.games[0].trial.is_none());
    assert_eq!(
        commit_count(&cfg),
        snapshots_before + 1,
        "the trial never became a snapshot"
    );
    let log: Vec<_> = list_snapshots(&cfg, &id(), "", 100)
        .unwrap()
        .into_iter()
        .map(|c| c.message)
        .collect();
    assert!(log.iter().all(|m| !m.contains("Rollback")), "{log:?}");
    assert!(
        list_safety_backups(&cfg, &cfg.games[0])
            .iter()
            .any(|b| b.reason.contains("reverting trial")),
        "the trial's files were zipped before reverting"
    );
    // The private copy of the old saves stays until the config that no longer lists the
    // trial is saved; the next job (or this call) removes it.
    sweep_ended_trials(&cfg);
    assert!(
        !trials_root(&cfg).join("steam_trial_game").exists(),
        "untracked trial leaves nothing behind"
    );
}

#[test]
fn trial_blocks_snapshots_and_other_replacements() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    let head_before = commit_count(&cfg);

    write(&dir.join("slot1.sav"), "v1 played");
    let out = sync(&mut cfg);
    assert_eq!(out.skipped, vec![(id(), SkipReason::TrialActive)]);
    assert!(out.committed_sha.is_none());
    assert_eq!(commit_count(&cfg), head_before);
    assert!(
        cfg.games[0]
            .last_sync_status
            .as_deref()
            .unwrap()
            .starts_with("Trial:")
    );

    assert!(
        start_trial(
            &mut cfg,
            &id(),
            &Revision::new(&hashes[1]),
            opts(TrialRevert::Manual, false)
        )
        .is_err()
    );
    assert!(
        rollback_game_to_commit(
            &mut cfg,
            &id(),
            &Revision::new(&hashes[1]),
            RemoteMode::LocalOnly,
            RunningGames::Known(&BTreeSet::new())
        )
        .is_err()
    );
    let profile =
        create_profile(&mut cfg, &id(), "Other", "", ProfileStart::Empty).unwrap();
    assert!(
        switch_profile(
            &mut cfg,
            &id(),
            &profile,
            RemoteMode::LocalOnly,
            RunningGames::Known(&BTreeSet::new())
        )
        .is_err()
    );
    assert_eq!(
        read(&dir.join("slot1.sav")),
        "v1 played",
        "nothing replaced the trial files"
    );
}

#[test]
fn revert_rebaselines_so_the_next_sync_sees_nothing_to_do() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    write(&dir.join("slot1.sav"), "v1 played");
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    let before = commit_count(&cfg);
    let out = sync(&mut cfg);
    assert_eq!(out.unchanged, vec![id()], "{out:?}");
    assert!(out.committed_sha.is_none());
    assert!(out.conflicts.is_empty());
    assert_eq!(commit_count(&cfg), before);
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
}

#[test]
fn tracking_records_checkpoints_and_the_exact_changes() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[1]),
        opts(TrialRevert::WhenGameCloses, true),
    )
    .unwrap();
    assert_eq!(read(&dir.join("bonus.sav")), "extra");

    write(&dir.join("slot1.sav"), "v2 played a lot");
    write(&dir.join("fresh.sav"), "new");
    fs::remove_file(dir.join("bonus.sav")).unwrap();
    checkpoint_trial(&mut cfg, &id(), "game closed").unwrap();

    let trial = cfg.games[0].trial.clone().unwrap();
    assert_eq!(trial.checkpoints.len(), 1);
    let cp = &trial.checkpoints[0];
    assert_eq!((cp.added, cp.changed, cp.removed), (1, 1, 1));
    let changes = trial_changes(&cfg, &cfg.games[0], &trial.id, cp.n);
    let kind = |path: &str| changes.iter().find(|c| c.path == path).map(|c| c.kind);
    assert_eq!(kind("fresh.sav"), Some(ChangeKind::Added));
    assert_eq!(kind("slot1.sav"), Some(ChangeKind::Changed));
    assert_eq!(kind("bonus.sav"), Some(ChangeKind::Removed));

    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(cfg.games[0].trial.is_none());
    let finished = &cfg.games[0].trial_history;
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].outcome, "reverted");
    assert_eq!(finished[0].checkpoints.len(), 2, "game closed + reverted");
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
    assert!(!dir.join("fresh.sav").exists());

    // The result can be put back, or saved as a profile.
    let trial_id = finished[0].id.clone();
    apply_checkpoint(&mut cfg, &id(), &trial_id, 1).unwrap();
    assert_eq!(read(&dir.join("slot1.sav")), "v2 played a lot");
    assert_eq!(read(&dir.join("fresh.sav")), "new");
    assert!(!dir.join("bonus.sav").exists());
}

#[test]
fn without_tracking_nothing_is_recorded() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[1]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    write(&dir.join("slot1.sav"), "changed");
    checkpoint_trial(&mut cfg, &id(), "game closed").unwrap();
    assert!(cfg.games[0].trial.as_ref().unwrap().checkpoints.is_empty());
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(cfg.games[0].trial_history.is_empty());
}

#[test]
fn kept_trial_becomes_a_normal_snapshot_on_top() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    let before = commit_count(&cfg);
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    write(&dir.join("slot1.sav"), "v1 continued");
    let report = end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Keep,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(report.kept);
    assert!(cfg.games[0].trial.is_none());
    assert_eq!(read(&dir.join("slot1.sav")), "v1 continued");
    let log = list_snapshots(&cfg, &id(), "", 100).unwrap();
    assert_eq!(log.len(), before + 1);
    assert!(
        log[0].message.contains("Kept trial of test snapshot"),
        "{}",
        log[0].message
    );
    // Backups work again.
    write(&dir.join("slot1.sav"), "v1 later");
    assert_eq!(sync(&mut cfg).uploaded, vec![id()]);
}

#[test]
fn trial_result_can_be_saved_as_a_new_profile() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, true),
    )
    .unwrap();
    write(&dir.join("slot1.sav"), "v1 alt ending");
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    let trial_id = cfg.games[0].trial_history[0].id.clone();
    checkpoint_to_new_profile(
        &mut cfg,
        &id(),
        &trial_id,
        1,
        "Alt ending",
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert_eq!(cfg.games[0].profiles.len(), 1);
    assert_eq!(cfg.games[0].active_profile, "alt_ending");
    assert_eq!(read(&dir.join("slot1.sav")), "v1 alt ending");
    // The main profile still has what it had.
    switch_profile(
        &mut cfg,
        &id(),
        "",
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
}

#[test]
fn startup_recovery_follows_the_rules() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    let none = BTreeSet::new();
    let running: BTreeSet<GameId> = [id()].into();

    // Manual trials stay.
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    assert!(
        settle_on_startup(&mut cfg, &none, SettleScope::IncludeAppClose).is_empty()
    );
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();

    // "When the game closes": waits until the game has been seen, then reverts when it is gone.
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::WhenGameCloses, false),
    )
    .unwrap();
    assert!(
        settle_on_startup(&mut cfg, &none, SettleScope::IncludeAppClose).is_empty(),
        "game never started"
    );
    cfg.games[0].trial.as_mut().unwrap().game_ran = true;
    assert!(
        settle_on_startup(&mut cfg, &running, SettleScope::IncludeAppClose).is_empty(),
        "still running"
    );
    assert_eq!(read(&dir.join("slot1.sav")), "v1");
    let done = settle_on_startup(&mut cfg, &none, SettleScope::IncludeAppClose);
    assert_eq!(done.len(), 1);
    assert!(done[0].1.is_ok());
    assert_eq!(read(&dir.join("slot1.sav")), "v3");

    // "When SaveVault closes": reverted at the next start, unless another window is open
    // (then only a deferred one is) or the game is running.
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::WhenAppCloses, false),
    )
    .unwrap();
    assert!(settle_on_startup(&mut cfg, &none, SettleScope::GameCloseOnly).is_empty());
    assert!(
        settle_on_startup(&mut cfg, &running, SettleScope::IncludeAppClose).is_empty()
    );
    cfg.games[0].trial.as_mut().unwrap().deferred = true;
    assert!(
        settle_on_startup(&mut cfg, &running, SettleScope::IncludeAppClose).is_empty()
    );
    assert_eq!(
        settle_on_startup(&mut cfg, &none, SettleScope::GameCloseOnly).len(),
        1
    );
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
    assert!(cfg.games[0].trial.is_none());
}

#[test]
fn revert_still_works_when_safety_backups_are_off() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    cfg.safety_backups = false;
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    write(&dir.join("slot1.sav"), "x");
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
}

#[test]
fn a_lost_origin_backup_refuses_to_wipe_the_saves() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    let trial_id = cfg.games[0].trial.as_ref().unwrap().id.clone();
    fs::remove_file(
        trials_root(&cfg)
            .join("steam_trial_game")
            .join(&trial_id)
            .join("origin.zip"),
    )
    .unwrap();
    assert!(
        end_trial(
            &mut cfg,
            &id(),
            TrialEnd::Revert,
            RunningGuard::IgnoreRunning,
            RemoteMode::LocalOnly
        )
        .is_err()
    );
    assert_eq!(read(&dir.join("slot1.sav")), "v1", "files untouched");
    assert!(
        cfg.games[0].trial.is_some(),
        "trial still active so the player can keep it"
    );
}

#[test]
fn old_configs_without_trial_fields_still_load() {
    let json = r#"{"id":"steam:x","name":"X","game_slug":"x","provider":"Steam","save_dir":"/s","enabled":true,
        "sync_selection":"EntireFolder","sync_across_providers":false}"#;
    let game: GameEntry = serde_json::from_str(json).unwrap();
    assert!(game.trial.is_none() && game.trial_history.is_empty());
    let back = serde_json::to_string(&game).unwrap();
    assert!(
        !back.contains("trial"),
        "nothing is written for games without a trial"
    );
}

#[test]
fn trial_blocks_cloud_sync_and_reverts_cleanly_before_downloading() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine_with_remote(tmp.path(), "pc_a", Some(&remote));
    let mut b = machine_with_remote(tmp.path(), "pc_b", Some(&remote));

    let a_dir = tmp.path().join("pc_a/saves");
    let b_dir = tmp.path().join("pc_b/saves");
    fs::create_dir_all(&b_dir).unwrap();

    let mk_game = |dir: PathBuf| GameEntry {
        id: id(),
        name: "Trial Cloud Game".to_string(),
        game_slug: "trial_game".to_string(),
        provider: Provider::Steam,
        save_dir: dir,
        enabled: true,
        ..Default::default()
    };
    a.games.push(mk_game(a_dir.clone()));
    b.games.push(mk_game(b_dir.clone()));

    let sync_remote = |cfg: &mut AppConfig| {
        sync_games(
            cfg,
            &[id()],
            SyncOptions {
                remote: RemoteMode::PushAndPull,
                ..Default::default()
            },
        )
        .unwrap()
    };

    write(&a_dir.join("slot1.sav"), "v1");
    assert!(sync_remote(&mut a).pushed_to_remote);
    write(&a_dir.join("slot1.sav"), "v2");
    assert!(sync_remote(&mut a).pushed_to_remote);
    assert_eq!(sync_remote(&mut b).downloaded, vec![id()]);
    assert_eq!(read(&b_dir.join("slot1.sav")), "v2");

    let mut hashes: Vec<String> = list_snapshots(&a, &id(), "", 50)
        .unwrap()
        .into_iter()
        .map(|c| c.commit_hash)
        .collect();
    hashes.reverse();

    start_trial(
        &mut a,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    assert_eq!(read(&a_dir.join("slot1.sav")), "v1");

    // Machine B advances to v3 and pushes while Machine A is in a trial.
    write(&b_dir.join("slot1.sav"), "v3");
    let out_b = sync_remote(&mut b);
    assert_eq!(out_b.uploaded, vec![id()]);
    assert!(out_b.pushed_to_remote);

    // Machine A must stay in its trial and not overwrite trial files or trigger a conflict.
    let out_a = sync_remote(&mut a);
    assert_eq!(out_a.skipped, vec![(id(), SkipReason::TrialActive)]);
    assert!(out_a.downloaded.is_empty());
    assert_eq!(read(&a_dir.join("slot1.sav")), "v1");

    // Reverting restores v2; the subsequent sync downloads v3 cleanly with no conflict.
    end_trial(
        &mut a,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::PushAndPull,
    )
    .unwrap();
    assert_eq!(read(&a_dir.join("slot1.sav")), "v2");

    let out_after = sync_remote(&mut a);
    assert_eq!(out_after.downloaded, vec![id()], "{out_after:?}");
    assert!(out_after.conflicts.is_empty());
    assert_eq!(read(&a_dir.join("slot1.sav")), "v3");
}

#[test]
fn cross_provider_siblings_do_not_receive_trial_files() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path());
    let steam_dir = tmp.path().join("steam_saves");
    let gog_dir = tmp.path().join("gog_saves");
    let steam_id = GameId::new("steam:linked_trial");
    let gog_id = GameId::new("gog:linked_trial");

    cfg.games.push(GameEntry {
        id: steam_id.clone(),
        name: "Linked Trial".to_string(),
        game_slug: "linked_trial".to_string(),
        provider: Provider::Steam,
        save_dir: steam_dir.clone(),
        enabled: true,
        sync_across_providers: true,
        ..Default::default()
    });
    cfg.games.push(GameEntry {
        id: gog_id.clone(),
        name: "Linked Trial".to_string(),
        game_slug: "linked_trial".to_string(),
        provider: Provider::Gog,
        save_dir: gog_dir.clone(),
        enabled: true,
        sync_across_providers: true,
        ..Default::default()
    });

    write(&steam_dir.join("slot.sav"), "v1");
    write(&gog_dir.join("slot.sav"), "v1");
    sync_games(
        &mut cfg,
        &[steam_id.clone(), gog_id.clone()],
        SyncOptions::default(),
    )
    .unwrap();

    write(&steam_dir.join("slot.sav"), "v2");
    write(&gog_dir.join("slot.sav"), "v2");
    sync_games(
        &mut cfg,
        &[steam_id.clone(), gog_id.clone()],
        SyncOptions::default(),
    )
    .unwrap();

    let mut hashes: Vec<String> = list_snapshots(&cfg, &steam_id, "", 50)
        .unwrap()
        .into_iter()
        .map(|c| c.commit_hash)
        .collect();
    hashes.reverse();

    start_trial(
        &mut cfg,
        &steam_id,
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    assert_eq!(read(&steam_dir.join("slot.sav")), "v1");

    // Edit Steam's trial save so its mtime is newer than GOG's v2 save.
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&steam_dir.join("slot.sav"), "v1 trial played");

    let out = sync_games(
        &mut cfg,
        &[steam_id.clone(), gog_id.clone()],
        SyncOptions::default(),
    )
    .unwrap();
    assert!(
        out.skipped.contains(&(steam_id, SkipReason::TrialActive)),
        "{out:?}"
    );
    assert_eq!(
        read(&gog_dir.join("slot.sav")),
        "v2",
        "GOG sibling must keep v2 during Steam's trial"
    );
    assert_eq!(read(&steam_dir.join("slot.sav")), "v1 trial played");
}

// ---- A trial that is cut short, or ended on a stale config ------------------------------

fn extra_folder(name: &str, path: PathBuf, enabled: bool) -> SaveRoot {
    SaveRoot {
        id: name.to_string(),
        label: name.to_string(),
        path,
        enabled,
        ..Default::default()
    }
}

#[test]
fn reverting_leaves_a_folder_alone_that_was_off_when_the_trial_began() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _dir, hashes) = setup(tmp.path());
    let settings = tmp.path().join("settings");
    cfg.games[0]
        .extra_roots
        .push(extra_folder("settings", settings.clone(), false));
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    // Meanwhile the player switches that folder on, and it holds files SaveVault never saw.
    cfg.games[0].extra_roots[0].enabled = true;
    write(&settings.join("video.ini"), "mine");

    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();

    assert_eq!(read(&settings.join("video.ini")), "mine");
}

#[test]
fn reverting_leaves_a_folder_alone_whose_drive_was_unplugged_when_the_trial_began() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _dir, hashes) = setup(tmp.path());
    let on_usb = tmp.path().join("usb_saves");
    cfg.games[0]
        .extra_roots
        .push(extra_folder("usb", on_usb.clone(), true));
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    // The drive is plugged in again while the trial runs.
    write(&on_usb.join("slot.sav"), "on the usb drive");

    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();

    assert_eq!(read(&on_usb.join("slot.sav")), "on the usb drive");
}

#[test]
fn a_trial_can_still_be_reverted_when_the_end_never_reached_the_saved_config() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    let config_on_disk = cfg.clone();
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    // The process stopped before the new config was saved: the old one still lists the trial.
    let mut stale = config_on_disk;

    let second = end_trial(
        &mut stale,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    );

    assert!(second.is_ok(), "{second:?}");
    assert!(stale.games[0].trial.is_none());
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
}

#[test]
fn a_trial_started_but_never_recorded_comes_back_at_the_next_job() {
    use save_game_manager::instance::JobLock;
    use save_game_manager::overwrite::{RecoveryOutcome, recover_interrupted};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, dir, hashes) = setup(tmp.path());
    let config_on_disk = cfg.clone();
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    assert_eq!(read(&dir.join("slot1.sav")), "v1");
    // The process stopped before the config that lists the trial was saved.
    let mut restarted = config_on_disk;
    assert!(restarted.games[0].trial.is_none());
    let lock = JobLock::try_acquire_at(&tmp.path().join("job.lock")).unwrap();

    let report = recover_interrupted(
        &mut restarted,
        &lock,
        RunningGames::Known(&BTreeSet::new()),
    );

    assert!(report.config_changed);
    assert_eq!(report.notices.len(), 1, "{report:?}");
    assert_eq!(report.notices[0].outcome, RecoveryOutcome::TrialRestored);
    assert!(restarted.games[0].trial.is_some());
    // The older save is not backed up as the newest one; reverting puts v3 back.
    let outcome = sync(&mut restarted);
    assert_eq!(outcome.skipped, vec![(id(), SkipReason::TrialActive)]);
    end_trial(
        &mut restarted,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert_eq!(read(&dir.join("slot1.sav")), "v3");
}

#[test]
fn an_ended_trial_does_not_come_back_at_the_next_job() {
    use save_game_manager::instance::JobLock;
    use save_game_manager::overwrite::recover_interrupted;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _dir, hashes) = setup(tmp.path());
    start_trial(
        &mut cfg,
        &id(),
        &Revision::new(&hashes[0]),
        opts(TrialRevert::Manual, false),
    )
    .unwrap();
    end_trial(
        &mut cfg,
        &id(),
        TrialEnd::Revert,
        RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    let lock = JobLock::try_acquire_at(&tmp.path().join("job.lock")).unwrap();

    let report =
        recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));

    assert!(report.notices.is_empty(), "{report:?}");
    assert!(cfg.games[0].trial.is_none());
    assert!(!trials_root(&cfg).join("steam_trial_game").exists());
}
