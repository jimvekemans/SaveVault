//! End-to-end tests for the v2 engine: two-way sync between machines, conflicts, safety
//! backups, profiles, multi-root games, mod fingerprints, detection, and config migration.

use save_game_manager::models::{
    AccountSync, GameId, RemoteMode, RemoteUrl, RepoLayout, Secret, StoreState,
};
use save_game_manager::steam_accounts::SteamAccountId;

fn account(raw: &str) -> SteamAccountId {
    SteamAccountId::parse(raw).unwrap()
}
use save_game_manager::config::{default_config, load_config, save_config};
use save_game_manager::detect::db::SaveDb;
#[cfg(target_os = "linux")]
use save_game_manager::detect::{AUTO_ENABLE_CONFIDENCE, apply_detection};
use save_game_manager::detect::{
    ConfigRoots, detect_game, merge_scan_results, scan_installed_games,
};
use save_game_manager::git_ops::{
    PROFILES_DIR, ROOTS_DIR, Revision, SNAPSHOT_META_FILE, apply_auth_to_git_command,
};
use save_game_manager::models::{
    AppConfig, AuthMethod, ConflictPolicy, DetectionSource, GameEntry, ModSource,
    ModSourceKind, Provider, ProviderLibraryConfig, RootKind, SaveRoot,
    SyncSelectionMode,
};
use save_game_manager::overwrite::RunningGames;
use save_game_manager::profiles::{
    ProfileStart, create_profile, delete_profile, profile_summaries, rename_profile,
    switch_profile,
};
use save_game_manager::safety::{
    list_safety_backups, read_backup_info, restore_roots_zip,
};
use save_game_manager::sync_engine::{
    GameHealth, HealthInputs, ProcessState, SkipReason, SnapshotFolder, SyncOptions,
    game_health, list_snapshots, live_state, preview_restore, pull_cloud_catalog,
    read_snapshot_meta, remove_game_entry, repo_subpath_for_game,
    resolve_conflict_keep_local, resolve_conflict_use_cloud, rollback_game_to_commit,
    sync_games,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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

fn game(name: &str, save_dir: PathBuf) -> GameEntry {
    let slug = name.to_lowercase().replace(' ', "_");
    GameEntry {
        id: GameId::new(format!("steam:{slug}")),
        name: name.to_string(),
        game_slug: slug,
        provider: Provider::Steam,
        save_dir,
        enabled: true,
        ..Default::default()
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn sync(cfg: &mut AppConfig, id: &str) -> save_game_manager::sync_engine::SyncOutcome {
    sync_games(
        cfg,
        &[GameId::new(id)],
        SyncOptions {
            remote: RemoteMode::PushAndPull,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn unchanged_saves_do_not_create_snapshots() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let dir = tmp.path().join("saves");
    write(&dir.join("slot1.sav"), "v1");
    cfg.games.push(game("Quiet Game", dir.clone()));

    let first = sync(&mut cfg, "steam:quiet_game");
    assert_eq!(first.uploaded, vec!["steam:quiet_game"]);
    assert!(first.committed_sha.is_some());
    assert!(!first.pushed_to_remote, "no remote configured");

    let second = sync(&mut cfg, "steam:quiet_game");
    assert!(second.uploaded.is_empty());
    assert_eq!(second.unchanged, vec!["steam:quiet_game"]);
    assert!(second.committed_sha.is_none());
    assert_eq!(
        list_snapshots(&cfg, &GameId::new("steam:quiet_game"), "", 50)
            .unwrap()
            .len(),
        1
    );

    let live = live_state(&cfg, &cfg.games[0]);
    assert_eq!(
        game_health(
            &cfg.games[0],
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: Some(&live)
            }
        ),
        GameHealth::Protected
    );
    write(&dir.join("slot1.sav"), "v2 longer");
    let live = live_state(&cfg, &cfg.games[0]);
    assert_eq!(
        game_health(
            &cfg.games[0],
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: Some(&live)
            }
        ),
        GameHealth::ChangesPending
    );
    assert_eq!(
        game_health(
            &cfg.games[0],
            HealthInputs {
                process: ProcessState::Running,
                store: StoreState::On,
                live: Some(&live)
            }
        ),
        GameHealth::Running
    );
}

#[test]
fn saves_travel_between_two_machines_with_safety_backup() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "desktop", Some(&remote));
    let mut b = machine(tmp.path(), "laptop", Some(&remote));

    let a_dir = tmp.path().join("desktop/saves");
    let b_dir = tmp.path().join("laptop/saves");
    write(&a_dir.join("slot1.sav"), "from desktop");
    write(&a_dir.join("sub/extra.dat"), "extra");
    a.games.push(game("Travel Game", a_dir.clone()));
    fs::create_dir_all(&b_dir).unwrap();
    b.games.push(game("Travel Game", b_dir.clone()));

    let out_a = sync(&mut a, "steam:travel_game");
    assert!(out_a.pushed_to_remote, "{:?}", out_a.push_error);

    // The laptop has the game but no saves: they arrive.
    let out_b = sync(&mut b, "steam:travel_game");
    assert_eq!(out_b.downloaded, vec!["steam:travel_game"]);
    assert_eq!(read(&b_dir.join("slot1.sav")), "from desktop");
    assert_eq!(read(&b_dir.join("sub/extra.dat")), "extra");

    // Progress on the laptop goes back to the desktop, which had not changed anything.
    write(&b_dir.join("slot1.sav"), "laptop progress");
    fs::remove_file(b_dir.join("sub/extra.dat")).unwrap();
    let out_b = sync(&mut b, "steam:travel_game");
    assert_eq!(out_b.uploaded, vec!["steam:travel_game"]);
    assert!(out_b.pushed_to_remote);

    let out_a = sync(&mut a, "steam:travel_game");
    assert_eq!(out_a.downloaded, vec!["steam:travel_game"]);
    assert_eq!(read(&a_dir.join("slot1.sav")), "laptop progress");
    assert!(
        !a_dir.join("sub/extra.dat").exists(),
        "deletions travel too"
    );

    // The desktop's previous files were zipped before being replaced.
    let backups = list_safety_backups(&a, &a.games[0]);
    assert_eq!(backups.len(), 1);
    let info = read_backup_info(&backups[0].path).unwrap();
    assert_eq!(info.game_id, "steam:travel_game");
    assert_eq!(info.machine, "desktop");
    let undo = tmp.path().join("undo");
    let n = restore_roots_zip(
        &backups[0].path,
        &[SaveRoot {
            id: "saves".into(),
            path: undo.clone(),
            ..Default::default()
        }],
    )
    .unwrap();
    assert_eq!(n, 2);
    assert_eq!(read(&undo.join("slot1.sav")), "from desktop");

    // Snapshots remember which machine made them.
    let timeline =
        list_snapshots(&a, &GameId::new("steam:travel_game"), "", 50).unwrap();
    assert_eq!(timeline[0].machine.as_deref(), Some("laptop"));
    assert_eq!(timeline.last().unwrap().machine.as_deref(), Some("desktop"));

    // Nothing left to do on either side.
    assert_eq!(sync(&mut a, "steam:travel_game").unchanged.len(), 1);
    assert_eq!(sync(&mut b, "steam:travel_game").unchanged.len(), 1);
}

#[test]
fn conflicting_progress_is_never_overwritten_silently() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "desktop", Some(&remote));
    let mut b = machine(tmp.path(), "laptop", Some(&remote));
    let a_dir = tmp.path().join("desktop/saves");
    let b_dir = tmp.path().join("laptop/saves");
    write(&a_dir.join("slot.sav"), "base");
    a.games.push(game("Clash", a_dir.clone()));
    fs::create_dir_all(&b_dir).unwrap();
    b.games.push(game("Clash", b_dir.clone()));
    sync(&mut a, "steam:clash");
    sync(&mut b, "steam:clash");

    // Both play offline-ish, then the desktop syncs first.
    write(&a_dir.join("slot.sav"), "desktop version");
    write(&b_dir.join("slot.sav"), "laptop version!");
    sync(&mut a, "steam:clash");

    let out_b = sync(&mut b, "steam:clash");
    assert_eq!(out_b.conflicts, vec!["steam:clash"]);
    assert!(out_b.uploaded.is_empty() && out_b.downloaded.is_empty());
    assert_eq!(
        read(&b_dir.join("slot.sav")),
        "laptop version!",
        "live saves untouched"
    );
    let conflict = b.games[0]
        .sync_state
        .conflict
        .clone()
        .expect("conflict recorded");
    assert_eq!(conflict.cloud_machine.as_deref(), Some("desktop"));
    assert_eq!(
        game_health(
            &b.games[0],
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: None
            }
        ),
        GameHealth::Conflict
    );

    // Syncing again keeps asking instead of picking a side.
    let again = sync(&mut b, "steam:clash");
    assert_eq!(again.conflicts, vec!["steam:clash"]);
    assert_eq!(read(&b_dir.join("slot.sav")), "laptop version!");

    // Choosing the cloud version keeps the laptop's files in a safety zip.
    let restored = resolve_conflict_use_cloud(
        &mut b,
        &GameId::new("steam:clash"),
        RemoteMode::PushAndPull,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(restored, 1);
    assert_eq!(read(&b_dir.join("slot.sav")), "desktop version");
    assert!(b.games[0].sync_state.conflict.is_none());
    let backups = list_safety_backups(&b, &b.games[0]);
    assert!(!backups.is_empty());
    let undo = tmp.path().join("undo");
    restore_roots_zip(
        &backups[0].path,
        &[SaveRoot {
            id: "saves".into(),
            path: undo.clone(),
            ..Default::default()
        }],
    )
    .unwrap();
    assert_eq!(read(&undo.join("slot.sav")), "laptop version!");

    // The other direction: keep this machine's saves.
    write(&a_dir.join("slot.sav"), "desktop again");
    write(&b_dir.join("slot.sav"), "laptop insists");
    sync(&mut a, "steam:clash");
    assert_eq!(sync(&mut b, "steam:clash").conflicts.len(), 1);
    let kept = resolve_conflict_keep_local(
        &mut b,
        &GameId::new("steam:clash"),
        RemoteMode::PushAndPull,
    )
    .unwrap();
    assert_eq!(kept.uploaded, vec!["steam:clash"]);
    assert!(kept.pushed_to_remote, "{:?}", kept.push_error);
    assert_eq!(read(&b_dir.join("slot.sav")), "laptop insists");
    assert_eq!(sync(&mut a, "steam:clash").downloaded.len(), 1);
    assert_eq!(read(&a_dir.join("slot.sav")), "laptop insists");
}

#[test]
fn conflict_policy_can_prefer_a_side_automatically() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "a", Some(&remote));
    let mut b = machine(tmp.path(), "b", Some(&remote));
    b.conflict_policy = ConflictPolicy::PreferCloud;
    let a_dir = tmp.path().join("a/saves");
    let b_dir = tmp.path().join("b/saves");
    write(&a_dir.join("s.sav"), "base");
    a.games.push(game("Auto", a_dir.clone()));
    fs::create_dir_all(&b_dir).unwrap();
    b.games.push(game("Auto", b_dir.clone()));
    sync(&mut a, "steam:auto");
    sync(&mut b, "steam:auto");

    write(&a_dir.join("s.sav"), "cloud side");
    write(&b_dir.join("s.sav"), "local side!");
    sync(&mut a, "steam:auto");
    let out = sync(&mut b, "steam:auto");
    assert_eq!(out.downloaded, vec!["steam:auto"]);
    assert_eq!(read(&b_dir.join("s.sav")), "cloud side");
    assert_eq!(list_safety_backups(&b, &b.games[0]).len(), 1);

    b.conflict_policy = ConflictPolicy::PreferLocal;
    write(&a_dir.join("s.sav"), "cloud side 2");
    write(&b_dir.join("s.sav"), "local side 2!");
    sync(&mut a, "steam:auto");
    let out = sync(&mut b, "steam:auto");
    assert_eq!(out.uploaded, vec!["steam:auto"]);
    assert_eq!(read(&b_dir.join("s.sav")), "local side 2!");
}

#[test]
fn offline_snapshots_on_both_machines_are_combined_per_game() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "a", Some(&remote));
    let mut b = machine(tmp.path(), "b", Some(&remote));
    for (cfg, m) in [(&mut a, "a"), (&mut b, "b")] {
        for g in ["One", "Two"] {
            let dir = tmp.path().join(m).join(g);
            fs::create_dir_all(&dir).unwrap();
            cfg.games.push(game(g, dir));
        }
    }
    write(&tmp.path().join("a/One/s.sav"), "one base");
    write(&tmp.path().join("a/Two/s.sav"), "two base");
    let ids = vec![GameId::new("steam:one"), GameId::new("steam:two")];
    let all = |cfg: &mut AppConfig, remote: RemoteMode| {
        sync_games(
            cfg,
            &ids,
            SyncOptions {
                remote,
                ..Default::default()
            },
        )
        .unwrap()
    };
    all(&mut a, RemoteMode::PushAndPull);
    assert_eq!(all(&mut b, RemoteMode::PushAndPull).downloaded.len(), 2);

    // Each machine snapshots a different game without reaching the cloud.
    write(&tmp.path().join("a/One/s.sav"), "one from a");
    write(&tmp.path().join("b/Two/s.sav"), "two from b");
    all(&mut a, RemoteMode::LocalOnly);
    all(&mut b, RemoteMode::LocalOnly);

    // A pushes; B has diverged history but touched a different game: both survive.
    assert!(all(&mut a, RemoteMode::PushAndPull).pushed_to_remote);
    let out_b = all(&mut b, RemoteMode::PushAndPull);
    assert!(out_b.conflicts.is_empty(), "{:?}", out_b.conflicts);
    assert!(out_b.pushed_to_remote, "{:?}", out_b.push_error);
    assert_eq!(read(&tmp.path().join("b/One/s.sav")), "one from a");
    assert_eq!(read(&tmp.path().join("b/Two/s.sav")), "two from b");
    let out_a = all(&mut a, RemoteMode::PushAndPull);
    assert_eq!(out_a.downloaded, vec!["steam:two"]);
    assert_eq!(read(&tmp.path().join("a/Two/s.sav")), "two from b");
}

#[test]
fn new_machine_learns_games_from_cloud_catalog_and_restores_on_install() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "old-pc", Some(&remote));
    let a_dir = tmp.path().join("old-pc/saves");
    write(&a_dir.join("hero.sav"), "level 40");
    let mut g = game("Catalog Quest", a_dir);
    g.save_dir_template = Some("<xdgConfig>/CatalogQuest".to_string());
    a.games.push(g);
    sync(&mut a, "steam:catalog_quest");

    let mut b = machine(tmp.path(), "new-pc", Some(&remote));
    let added = pull_cloud_catalog(&mut b).unwrap();
    assert_eq!(added, vec!["steam:catalog_quest"]);
    let placeholder = &b.games[0];
    assert!(placeholder.is_placeholder());
    assert!(!placeholder.enabled);
    assert_eq!(
        placeholder.detection.as_ref().unwrap().source,
        DetectionSource::Cloud
    );
    assert_eq!(
        game_health(
            placeholder,
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: None
            }
        ),
        GameHealth::NotInstalled
    );

    // Syncing a placeholder is a harmless no-op.
    let out = sync(&mut b, "steam:catalog_quest");
    assert_eq!(out.skipped.len(), 1);

    // Once the game is located (here: by hand), its saves come down.
    let b_dir = tmp.path().join("new-pc/saves");
    fs::create_dir_all(&b_dir).unwrap();
    b.games[0].save_dir = b_dir.clone();
    b.games[0].enabled = true;
    let out = sync(&mut b, "steam:catalog_quest");
    assert_eq!(out.downloaded, vec!["steam:catalog_quest"]);
    assert_eq!(read(&b_dir.join("hero.sav")), "level 40");

    // The catalog round-trips: the new PC's metadata still lists the game.
    assert!(pull_cloud_catalog(&mut a).unwrap().is_empty());
}

#[test]
fn reinstalled_game_gets_its_saves_back_and_missing_drive_is_left_alone() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let prefix = tmp.path().join("drive/compatdata/5/pfx");
    let dir = prefix.join("drive_c/users/steamuser/Saved Games/Thing");
    write(&dir.join("a.sav"), "precious");
    let mut g = game("Thing", dir.clone());
    g.prefix_dir = Some(prefix.clone());
    cfg.games.push(g);
    sync(&mut cfg, "steam:thing");

    // Prefix wiped by a reinstall: the empty folder must not be "synced" as a deletion.
    fs::remove_dir_all(&dir).unwrap();
    let out = sync(&mut cfg, "steam:thing");
    assert_eq!(out.downloaded, vec!["steam:thing"]);
    assert_eq!(read(&dir.join("a.sav")), "precious");

    // Drive unplugged: nothing is recreated elsewhere and the snapshot stays intact.
    let parked = tmp.path().join("unplugged");
    fs::rename(tmp.path().join("drive"), &parked).unwrap();
    let out = sync(&mut cfg, "steam:thing");
    assert_eq!(out.skipped.len(), 1);
    assert!(!dir.exists());
    assert_eq!(
        game_health(
            &cfg.games[0],
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: None
            }
        ),
        GameHealth::Unavailable
    );
    let repo_file = cfg
        .local_repo_path
        .join(repo_subpath_for_game(
            &cfg.games[0],
            RepoLayout::FolderPerProvider,
        ))
        .join("a.sav");
    assert_eq!(read(&repo_file), "precious");
}

#[test]
fn profiles_keep_separate_characters_for_single_slot_games() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let dir = tmp.path().join("saves");
    write(&dir.join("character.sav"), "warrior lvl 30");
    cfg.games.push(game("One Slot", dir.clone()));
    sync(&mut cfg, "steam:one_slot");
    rename_profile(&mut cfg, &GameId::new("steam:one_slot"), "", "Warrior").unwrap();

    // A fresh profile empties the save folder so the game starts a new character.
    let mage = create_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        "Mage",
        "magic only run",
        ProfileStart::Empty,
    )
    .unwrap();
    assert_eq!(mage, "mage");
    assert!(
        dir.join("character.sav").exists(),
        "creating does not touch live files"
    );
    switch_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        &mage,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert!(!dir.join("character.sav").exists());
    assert_eq!(cfg.games[0].active_profile, "mage");

    write(&dir.join("character.sav"), "mage lvl 5");
    sync(&mut cfg, "steam:one_slot");

    // Unsaved progress on the outgoing profile is captured automatically when switching.
    write(&dir.join("character.sav"), "mage lvl 6");
    let n = switch_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        "",
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(read(&dir.join("character.sav")), "warrior lvl 30");
    switch_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        &mage,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&dir.join("character.sav")), "mage lvl 6");

    // Repository layout and independent timelines.
    let game_dir = cfg.local_repo_path.join("steam/one_slot");
    assert_eq!(read(&game_dir.join("character.sav")), "warrior lvl 30");
    assert_eq!(
        read(&game_dir.join(PROFILES_DIR).join("mage/character.sav")),
        "mage lvl 6"
    );
    let main_tl = list_snapshots(&cfg, &GameId::new("steam:one_slot"), "", 50).unwrap();
    let mage_tl =
        list_snapshots(&cfg, &GameId::new("steam:one_slot"), &mage, 50).unwrap();
    assert!(
        main_tl
            .iter()
            .all(|c| c.changed_files.iter().all(|f| !f.contains(PROFILES_DIR)))
    );
    assert_eq!(mage_tl.len(), 2);

    let summaries = profile_summaries(&cfg, &GameId::new("steam:one_slot"));
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].name, "Warrior");
    assert!(summaries[1].active);
    assert_eq!(summaries[1].note, "magic only run");

    // A copy of the current profile, and one branched from an old snapshot.
    let copy = create_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        "Mage (evil ending)",
        "",
        ProfileStart::CopyOfCurrent,
    )
    .unwrap();
    assert_eq!(
        read(
            &game_dir
                .join(PROFILES_DIR)
                .join(&copy)
                .join("character.sav")
        ),
        "mage lvl 6"
    );
    let old = mage_tl.last().unwrap().commit_hash.clone();
    let branched = create_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        "Mage early",
        "",
        ProfileStart::FromSnapshot {
            profile: mage.clone(),
            commit: old,
        },
    )
    .unwrap();
    switch_profile(
        &mut cfg,
        &GameId::new("steam:one_slot"),
        &branched,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&dir.join("character.sav")), "mage lvl 5");

    // Guard rails.
    assert!(
        create_profile(
            &mut cfg,
            &GameId::new("steam:one_slot"),
            "mage",
            "",
            ProfileStart::Empty
        )
        .is_err()
    );
    assert!(
        delete_profile(&mut cfg, &GameId::new("steam:one_slot"), &branched).is_err(),
        "active profile"
    );
    assert!(
        delete_profile(&mut cfg, &GameId::new("steam:one_slot"), "").is_err(),
        "main profile"
    );
    delete_profile(&mut cfg, &GameId::new("steam:one_slot"), &copy).unwrap();
    assert!(!game_dir.join(PROFILES_DIR).join(&copy).exists());
    assert_eq!(cfg.games[0].profiles.len(), 2);

    // Switching always leaves a safety zip behind.
    assert!(!list_safety_backups(&cfg, &cfg.games[0]).is_empty());
}

#[test]
fn profiles_sync_between_machines_without_cross_talk() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "a", Some(&remote));
    let mut b = machine(tmp.path(), "b", Some(&remote));
    let a_dir = tmp.path().join("a/saves");
    let b_dir = tmp.path().join("b/saves");
    write(&a_dir.join("c.sav"), "main");
    a.games.push(game("Shared", a_dir.clone()));
    fs::create_dir_all(&b_dir).unwrap();
    b.games.push(game("Shared", b_dir.clone()));
    sync(&mut a, "steam:shared");

    let alt = create_profile(
        &mut a,
        &GameId::new("steam:shared"),
        "Alt",
        "",
        ProfileStart::Empty,
    )
    .unwrap();
    switch_profile(
        &mut a,
        &GameId::new("steam:shared"),
        &alt,
        RemoteMode::PushAndPull,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    write(&a_dir.join("c.sav"), "alt on a");
    sync(&mut a, "steam:shared");

    // B stays on the main profile: it receives main's saves and learns about "Alt".
    let out = sync(&mut b, "steam:shared");
    assert_eq!(out.downloaded, vec!["steam:shared"]);
    assert_eq!(read(&b_dir.join("c.sav")), "main");
    assert_eq!(b.games[0].profiles.len(), 1);
    assert_eq!(b.games[0].profiles[0].name, "Alt");

    // A's later Alt progress does not disturb B's main profile.
    write(&a_dir.join("c.sav"), "alt on a v2");
    sync(&mut a, "steam:shared");
    let out = sync(&mut b, "steam:shared");
    assert!(out.downloaded.is_empty() && out.conflicts.is_empty());
    assert_eq!(read(&b_dir.join("c.sav")), "main");

    // B can switch to Alt and gets A's character.
    switch_profile(
        &mut b,
        &GameId::new("steam:shared"),
        &alt,
        RemoteMode::PushAndPull,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&b_dir.join("c.sav")), "alt on a v2");
}

#[test]
fn extra_roots_and_mod_fingerprints_are_part_of_every_snapshot() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let saves = tmp.path().join("Documents/Modded/Saves");
    let settings = tmp.path().join("Documents/Modded/Settings");
    let mods = tmp.path().join("install/Mods");
    write(&saves.join("quick.ess"), "save A");
    write(&saves.join("autosave1.ess"), "auto");
    write(&settings.join("game.ini"), "shadows=high");
    write(&settings.join("Logs/run.log"), "noise");
    fs::create_dir_all(mods.join("SkyUI")).unwrap();
    fs::create_dir_all(mods.join("USSEP")).unwrap();

    let mut g = game("Modded", saves.clone());
    g.exclude_globs = vec!["autosave*".to_string()];
    g.extra_roots.push(SaveRoot {
        id: "config".into(),
        label: "Settings".into(),
        kind: RootKind::Config,
        path: settings.clone(),
        enabled: true,
        shared_across_profiles: true,
        ..Default::default()
    });
    g.mod_sources.push(ModSource {
        label: "Mods".into(),
        path: mods.clone(),
        kind: ModSourceKind::Folder,
        enabled: true,
    });
    cfg.games.push(g);

    let first = sync(&mut cfg, "steam:modded").committed_sha.unwrap();
    let game_dir = cfg.local_repo_path.join("steam/modded");
    assert!(game_dir.join("quick.ess").exists());
    assert!(
        !game_dir.join("autosave1.ess").exists(),
        "excluded by pattern"
    );
    assert_eq!(
        read(&game_dir.join(ROOTS_DIR).join("config/game.ini")),
        "shadows=high"
    );
    assert!(
        !game_dir.join(ROOTS_DIR).join("config/Logs").exists(),
        "transient folder skipped"
    );
    assert!(game_dir.join(SNAPSHOT_META_FILE).exists());

    // Change saves, settings and the mod list.
    write(&saves.join("quick.ess"), "save B!");
    write(&settings.join("game.ini"), "shadows=low");
    fs::remove_dir(mods.join("SkyUI")).unwrap();
    fs::create_dir_all(mods.join("Requiem")).unwrap();
    sync(&mut cfg, "steam:modded");

    let then = read_snapshot_meta(&cfg, &cfg.games[0], "", &Revision::new(&first))
        .unwrap()
        .mods
        .unwrap();
    assert_eq!(then.entries, vec!["Mods: SkyUI", "Mods: USSEP"]);
    let now = read_snapshot_meta(&cfg, &cfg.games[0], "", &Revision::new("HEAD"))
        .unwrap()
        .mods
        .unwrap();
    assert_eq!(now.entries, vec!["Mods: Requiem", "Mods: USSEP"]);

    // Preview, then restore the first snapshot: both roots go back, excluded files stay.
    let preview =
        preview_restore(&cfg, &GameId::new("steam:modded"), &Revision::new(&first))
            .unwrap();
    assert_eq!(preview.will_replace.len(), 2);
    assert!(preview.will_add.is_empty() && preview.will_remove.is_empty());
    assert_eq!(preview.snapshot_mods.unwrap().entries.len(), 2);

    rollback_game_to_commit(
        &mut cfg,
        &GameId::new("steam:modded"),
        &Revision::new(&first),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&saves.join("quick.ess")), "save A");
    assert_eq!(read(&settings.join("game.ini")), "shadows=high");
    assert_eq!(read(&saves.join("autosave1.ess")), "auto");
    assert_eq!(read(&settings.join("Logs/run.log")), "noise");

    // Shared roots are not swapped by profile switches; per-profile roots are.
    let alt = create_profile(
        &mut cfg,
        &GameId::new("steam:modded"),
        "Vanilla",
        "",
        ProfileStart::Empty,
    )
    .unwrap();
    switch_profile(
        &mut cfg,
        &GameId::new("steam:modded"),
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert!(!saves.join("quick.ess").exists());
    assert_eq!(
        read(&saves.join("autosave1.ess")),
        "auto",
        "excluded files are never touched"
    );
    assert_eq!(read(&settings.join("game.ini")), "shadows=high");
}

#[test]
fn removing_a_game_from_the_cloud_pauses_it_elsewhere_without_touching_saves() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "a", Some(&remote));
    let mut b = machine(tmp.path(), "b", Some(&remote));
    let a_dir = tmp.path().join("a/saves");
    let b_dir = tmp.path().join("b/saves");
    write(&a_dir.join("s.sav"), "data");
    a.games.push(game("Gone", a_dir));
    fs::create_dir_all(&b_dir).unwrap();
    b.games.push(game("Gone", b_dir.clone()));
    sync(&mut a, "steam:gone");
    sync(&mut b, "steam:gone");

    let removed = remove_game_entry(
        &mut a,
        &GameId::new("steam:gone"),
        SnapshotFolder::Delete,
        RemoteMode::PushAndPull,
    )
    .unwrap();
    assert!(removed.pushed_to_remote, "{:?}", removed.push_error);

    let out = sync(&mut b, "steam:gone");
    assert!(out.downloaded.is_empty() && out.uploaded.is_empty());
    assert_eq!(read(&b_dir.join("s.sav")), "data");
    assert!(!b.games[0].enabled);
    assert!(
        b.games[0]
            .last_sync_status
            .as_deref()
            .unwrap()
            .contains("removed")
    );
}

#[cfg(target_os = "linux")]
const DB_FIXTURE: &str = r#"
"Elden Ring":
  files:
    "<winAppData>/EldenRing/<storeUserId>":
      tags: [save]
      when: [{os: windows}]
    "<winAppData>/EldenRing/GraphicsConfig.xml":
      tags: [config]
      when: [{os: windows}]
  installDir: {"ELDEN RING": {}}
  steam: {id: 1245620}
"The Witcher 3: Wild Hunt":
  files:
    "<winDocuments>/The Witcher 3/*.settings":
      tags: [config]
      when: [{os: windows}]
    "<winDocuments>/The Witcher 3/gamesaves/*.sav":
      tags: [save]
      when: [{os: windows}]
    "<winDocuments>/The Witcher 3/gamesaves/*.png":
      tags: [save]
      when: [{os: windows}]
  steam: {id: 292030}
"Red Dead Redemption 2":
  files:
    "<winDocuments>/Rockstar Games/Red Dead Redemption 2/Profiles/<storeUserId>":
      tags: [save]
      when: [{os: windows}]
    "<winDocuments>/Rockstar Games/Red Dead Redemption 2/Settings":
      tags: [config]
      when: [{os: windows}]
  steam: {id: 1174180}
"Cloud Only":
  files:
    "<root>/userdata/<storeUserId>/555/remote":
      tags: [save]
      when: [{store: steam}]
  steam: {id: 555}
"Unplayed":
  files:
    "<winLocalAppData>/Unplayed/Saved/SaveGames":
      tags: [save]
      when: [{os: windows}]
  steam: {id: 777}
"#;

fn fake_steam(root: &Path, apps: &[(&str, &str, &str)]) -> Vec<ProviderLibraryConfig> {
    let steamapps = root.join("steamapps");
    fs::create_dir_all(steamapps.join("common")).unwrap();
    fs::create_dir_all(root.join("userdata")).unwrap();
    for (appid, name, installdir) in apps {
        write(
            &steamapps.join(format!("appmanifest_{appid}.acf")),
            &format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"{appid}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{installdir}\"\n}}\n"
            ),
        );
        fs::create_dir_all(steamapps.join("common").join(installdir)).unwrap();
        fs::create_dir_all(
            steamapps
                .join("compatdata")
                .join(appid)
                .join("pfx/drive_c/users/steamuser"),
        )
        .unwrap();
    }
    vec![ProviderLibraryConfig {
        provider: Provider::Steam,
        library_paths: vec![root.to_path_buf()],
        enabled: true,
    }]
}

// Proton scenario: needs Linux (Steam on Windows has no compatdata prefixes, and macOS
// filesystems ignore case, which this test relies on).
#[cfg(target_os = "linux")]
#[test]
fn detection_finds_exact_save_locations_from_database_cloud_and_smart_scan() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("Steam");
    let libs = fake_steam(
        &steam,
        &[
            ("1245620", "ELDEN RING", "ELDEN RING"),
            ("292030", "The Witcher 3: Wild Hunt", "The Witcher 3"),
            ("1174180", "Red Dead Redemption 2", "Red Dead Redemption 2"),
            ("555", "Cloud Only", "CloudOnly"),
            ("777", "Unplayed", "Unplayed"),
            ("888", "Indie Mystery", "IndieMystery"),
            ("999", "Never Launched", "NeverLaunched"),
            (
                "228980",
                "Steamworks Common Redistributables",
                "Steamworks Shared",
            ),
        ],
    );
    let user = |appid: &str| {
        steam.join(format!(
            "steamapps/compatdata/{appid}/pfx/drive_c/users/steamuser"
        ))
    };

    // Elden Ring: lowercase folder on disk, Steam-id subfolder.
    write(
        &user("1245620").join("AppData/Roaming/eldenring/76561198000000000/ER0000.sl2"),
        "er",
    );
    write(
        &user("1245620").join("AppData/Roaming/eldenring/GraphicsConfig.xml"),
        "<x/>",
    );
    // Witcher 3: saves next to unrelated files.
    write(
        &user("292030").join("Documents/The Witcher 3/gamesaves/Quick.sav"),
        "w3",
    );
    write(
        &user("292030").join("Documents/The Witcher 3/gamesaves/Quick.png"),
        "png",
    );
    write(
        &user("292030").join("Documents/The Witcher 3/user.settings"),
        "cfg",
    );
    write(
        &user("292030").join("Documents/The Witcher 3/crash.dmp"),
        "junk",
    );
    // RDR2: launcher junk beside the real profile folder.
    write(&user("1174180").join("Documents/Rockstar Games/Red Dead Redemption 2/Profiles/ABCD1234/SRDR30000"), "rdr");
    write(
        &user("1174180")
            .join("Documents/Rockstar Games/Red Dead Redemption 2/Settings/system.xml"),
        "cfg",
    );
    write(
        &user("1174180").join("Documents/Rockstar Games/Launcher/launcher.log"),
        "junk",
    );
    write(
        &user("1174180").join("Documents/Rockstar Games/Social Club/Profiles/x.dat"),
        "junk",
    );
    // Cloud-only game.
    write(&steam.join("userdata/42/555/remote/save.dat"), "cloud");
    // Unknown to the database, but its prefix has an obvious save folder.
    write(
        &user("888").join("AppData/LocalLow/Tiny Team/Indie Mystery/slot0.save"),
        "indie",
    );

    let db = SaveDb::from_manifest_yaml(DB_FIXTURE.as_bytes()).unwrap();
    let scanned = scan_installed_games(&libs, Some(&db), ConfigRoots::Skip);
    let by_id = |id: &str| {
        scanned
            .iter()
            .find(|(g, _)| g.id == id)
            .unwrap_or_else(|| panic!("{id} missing"))
    };
    assert!(
        !scanned
            .iter()
            .any(|(g, _)| g.name.contains("Redistributables"))
    );

    let (er, det) = by_id("steam:elden_ring");
    assert_eq!(
        er.save_dir,
        user("1245620").join("AppData/Roaming/eldenring")
    );
    assert_eq!(er.sync_selection, SyncSelectionMode::EntireFolder);
    assert_eq!(
        er.save_dir_template.as_deref(),
        Some("<winAppData>/EldenRing")
    );
    assert_eq!(det.info.source, DetectionSource::Database);
    assert!(det.info.confidence >= 90 && er.enabled);
    assert!(
        er.prefix_dir
            .as_ref()
            .unwrap()
            .ends_with("compatdata/1245620/pfx")
    );

    let (w3, _) = by_id("steam:the_witcher_3_wild_hunt");
    assert_eq!(
        w3.save_dir,
        user("292030").join("Documents/The Witcher 3/gamesaves")
    );
    assert_eq!(
        w3.sync_selection,
        SyncSelectionMode::SelectedFiles(vec![
            "*.png".to_string(),
            "*.sav".to_string()
        ])
    );
    let cfg_root = w3
        .extra_roots
        .iter()
        .find(|r| r.kind == RootKind::Config)
        .unwrap();
    assert_eq!(
        cfg_root.path,
        user("292030").join("Documents/The Witcher 3")
    );
    assert_eq!(cfg_root.include, vec!["*.settings"]);
    assert!(!cfg_root.enabled, "settings are opt-in");
    assert!(cfg_root.shared_across_profiles);

    let (rdr, _) = by_id("steam:red_dead_redemption_2");
    assert_eq!(
        rdr.save_dir,
        user("1174180").join("Documents/Rockstar Games/Red Dead Redemption 2/Profiles")
    );

    let (cloud, det) = by_id("steam:cloud_only");
    assert_eq!(cloud.save_dir, steam.join("userdata/42/555/remote"));
    assert_eq!(det.info.source, DetectionSource::Database);
    assert_eq!(
        cloud.save_dir_template.as_deref(),
        Some("<root>/userdata/<storeUserId>/555/remote")
    );

    let (unplayed, det) = by_id("steam:unplayed");
    assert_eq!(
        unplayed.save_dir,
        user("777").join("AppData/Local/Unplayed/Saved/SaveGames")
    );
    assert!(!unplayed.save_dir.exists());
    assert_eq!(det.info.confidence, 70);
    assert!(
        unplayed.enabled,
        "known location: tracked as soon as saves appear"
    );

    let (indie, det) = by_id("steam:indie_mystery");
    assert_eq!(
        indie.save_dir,
        user("888").join("AppData/LocalLow/Tiny Team/Indie Mystery")
    );
    assert_eq!(det.info.source, DetectionSource::Heuristic);
    assert!(
        det.info.confidence >= AUTO_ENABLE_CONFIDENCE,
        "{}",
        det.info.confidence
    );

    let (never, det) = by_id("steam:never_launched");
    assert!(never.is_placeholder());
    assert_eq!(det.info.confidence, 0);
    assert!(!never.enabled);

    // Merging: new games are added; an older, sloppier location becomes a suggestion only.
    let mut cfg = machine(tmp.path(), "pc", None);
    let mut legacy = game(
        "Red Dead Redemption 2",
        user("1174180").join("Documents/Rockstar Games"),
    );
    legacy.app_id = Some("1174180".into());
    cfg.games.push(legacy);
    let summary = merge_scan_results(&mut cfg, scanned);
    assert_eq!(summary.installed, 7);
    assert_eq!(summary.added.len(), 6);
    assert_eq!(summary.needs_review, vec!["steam:never_launched"]);
    assert!(
        summary
            .suggestions
            .contains_key("steam:red_dead_redemption_2")
    );
    let kept = cfg
        .games
        .iter()
        .find(|g| g.id == "steam:red_dead_redemption_2")
        .unwrap();
    assert!(
        kept.save_dir.ends_with("Rockstar Games"),
        "existing choice is not changed silently"
    );
    assert!(kept.prefix_dir.is_some(), "install facts are refreshed");

    // A folder the player chose to keep is not suggested again by the next scan.
    let mut kept_cfg = machine(tmp.path(), "kept", None);
    let mut chosen = game(
        "Red Dead Redemption 2",
        user("1174180").join("Documents/Rockstar Games"),
    );
    chosen.app_id = Some("1174180".into());
    chosen.detection = Some(save_game_manager::models::DetectionInfo {
        source: DetectionSource::Manual,
        confidence: 100,
        reason: "You chose to keep this folder.".into(),
        database_title: None,
    });
    kept_cfg.games.push(chosen);
    let rescanned = merge_scan_results(
        &mut kept_cfg,
        scan_installed_games(&libs, Some(&db), ConfigRoots::Skip),
    );
    assert!(
        !rescanned
            .suggestions
            .contains_key("steam:red_dead_redemption_2")
    );

    // With automatic tracking off, new games are only offered; ignored ones are not even that.
    let mut curated = machine(tmp.path(), "curated", None);
    curated.auto_track_new_games = false;
    curated
        .ignored_game_ids
        .push(GameId::new("steam:cloud_only"));
    let offered = merge_scan_results(
        &mut curated,
        scan_installed_games(&libs, Some(&db), ConfigRoots::Skip),
    );
    assert!(curated.games.is_empty() && offered.added.is_empty());
    assert_eq!(offered.untracked.len(), 6);
    assert!(!offered.untracked.iter().any(|g| g.id == "steam:cloud_only"));
    // A declined game is handed back on its own, for Find games to offer when asked to.
    assert_eq!(
        offered
            .declined
            .iter()
            .map(|g| g.id.as_str())
            .collect::<Vec<_>>(),
        vec!["steam:cloud_only"]
    );

    // Applying the suggestion on request moves it to the precise folder.
    let det = summary.suggestions["steam:red_dead_redemption_2"].clone();
    let g = cfg
        .games
        .iter_mut()
        .find(|g| g.id == "steam:red_dead_redemption_2")
        .unwrap();
    apply_detection(g, &det, ConfigRoots::Skip);
    assert!(g.save_dir.ends_with("Red Dead Redemption 2/Profiles"));

    // A hand-picked location is never overridden.
    g.detection.as_mut().unwrap().source = DetectionSource::Manual;
    g.save_dir = PathBuf::from("/somewhere/else");
    let again = detect_game(g, Some(&db));
    apply_detection(g, &again, ConfigRoots::Skip);
    assert_eq!(g.save_dir, PathBuf::from("/somewhere/else"));
}

// Proton scenario: needs Linux (Steam on Windows has no compatdata prefixes, and macOS
// filesystems ignore case, which this test relies on).
#[cfg(target_os = "linux")]
#[test]
fn cloud_placeholder_is_located_by_scan_and_restored_into_the_right_prefix() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let db = SaveDb::from_manifest_yaml(DB_FIXTURE.as_bytes()).unwrap();

    // Old PC: Elden Ring detected and synced.
    let steam_a = tmp.path().join("a/Steam");
    let libs_a = fake_steam(&steam_a, &[("1245620", "ELDEN RING", "ELDEN RING")]);
    write(
        &steam_a.join("steamapps/compatdata/1245620/pfx/drive_c/users/steamuser/AppData/Roaming/EldenRing/765/ER0000.sl2"),
        "200 hours",
    );
    let mut a = machine(tmp.path(), "a", Some(&remote));
    a.provider_libraries = libs_a.clone();
    merge_scan_results(
        &mut a,
        scan_installed_games(&libs_a, Some(&db), ConfigRoots::Skip),
    );
    assert!(sync(&mut a, "steam:elden_ring").pushed_to_remote);

    // New PC: nothing installed yet, catalog pulled.
    let mut b = machine(tmp.path(), "b", Some(&remote));
    assert_eq!(
        pull_cloud_catalog(&mut b).unwrap(),
        vec!["steam:elden_ring"]
    );

    // The game gets installed (different library path, never launched), then a scan runs.
    let steam_b = tmp.path().join("b/SteamLibrary");
    let libs_b = fake_steam(&steam_b, &[("1245620", "ELDEN RING", "ELDEN RING")]);
    b.provider_libraries = libs_b.clone();
    let summary = merge_scan_results(
        &mut b,
        scan_installed_games(&libs_b, Some(&db), ConfigRoots::Skip),
    );
    assert_eq!(summary.located, vec!["steam:elden_ring"]);
    assert!(summary.added.is_empty());
    let g = &b.games[0];
    assert!(g.enabled && !g.is_placeholder());
    let expected = steam_b.join("steamapps/compatdata/1245620/pfx/drive_c/users/steamuser/AppData/Roaming/EldenRing");
    assert_eq!(g.save_dir, expected);

    let out = sync(&mut b, "steam:elden_ring");
    assert_eq!(out.downloaded, vec!["steam:elden_ring"]);
    assert_eq!(read(&expected.join("765/ER0000.sl2")), "200 hours");
}

#[test]
fn legacy_config_is_migrated_with_backup_and_secrets_leave_the_config_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    let legacy = serde_json::json!({
        "repo_name": "save_game_manager",
        "local_repo_path": tmp.path().join("repo"),
        "auth": {"PersonalAccessToken": {"token": "ghp_legacysecret", "github_username": "someone"}},
        "separate_folder_per_provider": true,
        "global_sync_rate": "OnStartup",
        "split_large_saves": true,
        "lfs_warning_threshold_mb": 95,
        "chunk_size_mb": 45,
        "provider_libraries": [
            {"provider": "Steam", "library_paths": [], "enabled": true}
        ],
        "games": [{
            "id": "steam:old_game", "name": "Old Game", "game_slug": "old_game",
            "provider": "Steam", "app_id": "1", "install_dir": null,
            "save_dir": tmp.path().join("old_saves"), "enabled": true,
            "sync_selection": "EntireFolder", "sync_rate_override": null,
            "sync_across_providers": false, "last_synced_at": null,
            "last_sync_status": "Synced 2 file(s)"
        }],
        "theme_mode": "Dark",
        "sync_enabled": true
    });
    fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

    let cfg = load_config(&path).unwrap();
    assert_eq!(
        cfg.schema_version,
        save_game_manager::models::CONFIG_SCHEMA_VERSION
    );
    assert!(cfg.onboarding_done, "existing setups skip first-run");
    assert!(!cfg.machine_name.is_empty());
    assert!(
        cfg.safety_backups && cfg.backup_on_game_exit && cfg.auto_update_detection_db
    );
    assert!(
        !cfg.auto_track_new_games,
        "a hand-curated list is not extended silently"
    );
    assert_eq!(cfg.games[0].active_profile, "");
    assert!(
        cfg.provider_libraries
            .iter()
            .any(|l| l.provider == Provider::Lutris)
    );
    assert_eq!(cfg.auth.pat_token(), Some("ghp_legacysecret"));

    // The token is gone from config.json and lives in a private secrets file.
    let on_disk = fs::read_to_string(&path).unwrap();
    assert!(!on_disk.contains("ghp_legacysecret"));
    let secrets = tmp.path().join("secrets.json");
    assert!(
        fs::read_to_string(&secrets)
            .unwrap()
            .contains("ghp_legacysecret")
    );
    let bak_text = fs::read_to_string(tmp.path().join("config.json.v0.bak")).unwrap();
    assert!(!bak_text.contains("ghp_legacysecret"));
    assert!(bak_text.contains("Old Game"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [&path, &secrets, &tmp.path().join("config.json.v0.bak")] {
            assert_eq!(
                fs::metadata(f).unwrap().permissions().mode() & 0o777,
                0o600,
                "{}",
                f.display()
            );
        }
    }

    // Round-trips, and clearing the token removes the secrets file.
    let mut reloaded = load_config(&path).unwrap();
    assert_eq!(reloaded, cfg);
    if let AuthMethod::PersonalAccessToken { token, .. } = &mut reloaded.auth {
        *token = Secret::default();
    }
    save_config(&path, &reloaded).unwrap();
    assert!(!secrets.exists());
}

#[test]
fn git_credentials_travel_in_the_environment_and_only_to_github() {
    let mut cmd = Command::new("git");
    apply_auth_to_git_command(
        &mut cmd,
        &AuthMethod::PersonalAccessToken {
            token: Secret::new("ghp_topsecret"),
            github_username: "u".into(),
        },
    );
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        args.is_empty(),
        "nothing secret on the command line: {args:?}"
    );
    let envs: Vec<(String, String)> = cmd
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    let key = envs.iter().find(|(k, _)| k == "GIT_CONFIG_KEY_0").unwrap();
    assert_eq!(key.1, "http.https://github.com/.extraheader");
    let value = envs
        .iter()
        .find(|(k, _)| k == "GIT_CONFIG_VALUE_0")
        .unwrap();
    assert!(value.1.starts_with("Authorization: Basic "));
    assert!(
        !value.1.contains("ghp_topsecret"),
        "token is encoded, not literal"
    );
}

#[cfg(unix)]
#[test]
fn one_unreadable_game_does_not_stop_the_others_from_being_saved() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let good = tmp.path().join("good");
    let bad = tmp.path().join("bad");
    write(&good.join("slot1.sav"), "fine");
    write(&bad.join("a_first.sav"), "copied before the failure");
    write(&bad.join("z_locked.sav"), "cannot be read");
    cfg.games.push(game("Bad Game", bad.clone()));
    cfg.games.push(game("Good Game", good));
    fs::set_permissions(bad.join("z_locked.sav"), fs::Permissions::from_mode(0o000))
        .unwrap();
    // Running as root ignores file modes; the scenario cannot be set up then.
    if fs::read(bad.join("z_locked.sav")).is_ok() {
        return;
    }

    let ids = [
        GameId::new("steam:bad_game"),
        GameId::new("steam:good_game"),
    ];
    let outcome = sync_games(&mut cfg, &ids, SyncOptions::default())
        .expect("the pass itself succeeds");

    assert_eq!(
        outcome.uploaded,
        vec!["steam:good_game"],
        "the healthy game is saved"
    );
    let (id, why) = outcome
        .skipped
        .first()
        .expect("the failing game is reported");
    assert_eq!(id, "steam:bad_game");
    assert!(matches!(why, SkipReason::SaveFailed(_)), "{why}");
    assert!(why.needs_attention());
    // `--json` consumers still see the message string.
    assert_eq!(
        serde_json::to_value(why).unwrap(),
        serde_json::json!(why.to_string())
    );
    // The half-copied folder of the failing game is not committed.
    assert!(
        !cfg.local_repo_path
            .join("steam/bad_game/a_first.sav")
            .exists()
    );
    assert_eq!(
        list_snapshots(&cfg, &GameId::new("steam:good_game"), "", 10)
            .unwrap()
            .len(),
        1
    );
    assert!(
        list_snapshots(&cfg, &GameId::new("steam:bad_game"), "", 10)
            .unwrap()
            .is_empty()
    );

    // Once the file is readable again the game is picked up normally.
    fs::set_permissions(bad.join("z_locked.sav"), fs::Permissions::from_mode(0o644))
        .unwrap();
    let retry = sync_games(&mut cfg, &ids, SyncOptions::default()).unwrap();
    assert_eq!(retry.uploaded, vec!["steam:bad_game"]);
}

#[test]
fn broken_settings_and_secrets_are_kept_aside_never_overwritten() {
    use save_game_manager::config::{
        load_config_or_archive, redact_url_credentials, url_has_credentials,
    };
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.json");

    // A settings file that cannot be parsed is moved aside; the app starts on defaults.
    fs::write(&path, "{ this is not json").unwrap();
    let (cfg, note) = load_config_or_archive(&path);
    assert!(note.expect("the user is told").contains("kept as"));
    assert!(cfg.games.is_empty());
    assert!(
        !path.exists(),
        "the broken file is no longer where a save would overwrite it"
    );
    let kept: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("config.json.unreadable-")
        })
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        fs::read_to_string(kept[0].path()).unwrap(),
        "{ this is not json"
    );

    // A remote URL carrying a token is stored with the secrets, not in config.json.
    let mut cfg = machine(tmp.path(), "solo", None);
    cfg.custom_remote_url = Some(RemoteUrl::new(
        "https://me:s3cret-token@git.example.org/saves.git",
    ));
    assert!(url_has_credentials(cfg.custom_remote().unwrap()));
    assert!(!url_has_credentials("https://git.example.org/saves.git"));
    assert!(!url_has_credentials("git@github.com:me/saves.git"));
    assert_eq!(
        redact_url_credentials("https://me:s3cret-token@git.example.org/saves.git"),
        "https://me:***@git.example.org/saves.git"
    );
    assert_eq!(
        redact_url_credentials("https://git.example.org/saves.git"),
        "https://git.example.org/saves.git"
    );
    save_config(&path, &cfg).unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("s3cret-token"));
    assert_eq!(
        load_config(&path).unwrap().custom_remote_url,
        cfg.custom_remote_url
    );

    // An unreadable secrets file fails load_config with an actionable message naming both files,
    // while load_config_or_archive preserves the valid config and warns the user.
    let secrets = tmp.path().join("secrets.json");
    fs::write(&secrets, "garbage").unwrap();
    let err = load_config(&path).unwrap_err().to_string();
    assert!(
        err.contains("secrets.json") && err.contains("secrets.json.unreadable-"),
        "{err}"
    );

    fs::write(&secrets, "garbage-again").unwrap();
    let (loaded, note) = load_config_or_archive(&path);
    assert_eq!(loaded.custom_remote_url, None);
    let note = note.expect("user should be warned");
    assert!(
        note.contains("secrets.json") && note.contains("secrets.json.unreadable-"),
        "{note}"
    );
    save_config(&path, &loaded).unwrap();
    let kept_secrets = fs::read_dir(tmp.path()).unwrap().flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("secrets.json.unreadable-")
    });
    assert!(kept_secrets);
}

// ---- History compaction -----------------------------------------------------------------

fn git_in(repo: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    )
}

fn snapshot(
    cfg: &mut AppConfig,
    id: &str,
    file: &Path,
    content: &str,
    label: Option<&str>,
    remote: RemoteMode,
) {
    write(file, content);
    sync_games(
        cfg,
        &[GameId::new(id)],
        SyncOptions {
            remote,
            label,
            ..Default::default()
        },
    )
    .unwrap();
}

fn pause_past_one_second() -> chrono::DateTime<chrono::Utc> {
    // Commit times have one-second resolution; step clearly over a boundary on both sides.
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let now = chrono::Utc::now();
    std::thread::sleep(std::time::Duration::from_millis(1200));
    now
}

#[test]
fn compacting_folds_old_snapshots_and_keeps_labelled_and_recent_ones() {
    use save_game_manager::sync_engine::compact_snapshot_history_before;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let dir = tmp.path().join("saves");
    let file = dir.join("slot.sav");
    cfg.games.push(game("Long Game", dir.clone()));
    let id = &GameId::new("steam:long_game");

    snapshot(
        &mut cfg,
        id.as_str(),
        &file,
        "v1 before the boss",
        Some("Before boss"),
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        id.as_str(),
        &file,
        "v2",
        None,
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        id.as_str(),
        &file,
        "v3",
        None,
        RemoteMode::LocalOnly,
    );
    let v2_hash = list_snapshots(&cfg, id, "", 50).unwrap()[1]
        .commit_hash
        .clone();
    let cutoff = pause_past_one_second();
    snapshot(
        &mut cfg,
        id.as_str(),
        &file,
        "v4",
        None,
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        id.as_str(),
        &file,
        "v5 newest",
        None,
        RemoteMode::LocalOnly,
    );
    assert_eq!(list_snapshots(&cfg, id, "", 50).unwrap().len(), 5);

    // Nothing is old enough: nothing happens.
    let long_ago = chrono::Utc::now() - chrono::Duration::days(30);
    assert!(
        compact_snapshot_history_before(&mut cfg, long_ago, RemoteMode::LocalOnly)
            .unwrap()
            .is_none()
    );

    let summary =
        compact_snapshot_history_before(&mut cfg, cutoff, RemoteMode::LocalOnly)
            .unwrap()
            .expect("there is old history to fold");
    assert!(
        summary.removed_snapshots >= 1,
        "the unlabelled v2 is folded away"
    );
    assert!(summary.backup_file.is_file());
    assert_eq!(summary.uploaded, None);

    // The timeline keeps the labelled snapshot, the starting point (v3) and everything newer.
    let after = list_snapshots(&cfg, id, "", 50).unwrap();
    assert_eq!(after.len(), 4);
    let oldest = after.last().unwrap();
    assert_eq!(oldest.label.as_deref(), Some("Before boss"));

    // The folded snapshot is really gone from the repository...
    let repo = cfg.local_repo_path.clone();
    assert!(!git_in(&repo, &["cat-file", "-e", &format!("{v2_hash}^{{commit}}")]).0);
    // ...but not from the safety copy made beforehand.
    let restored = tmp.path().join("from-bundle");
    assert!(
        Command::new("git")
            .arg("clone")
            .arg("-q")
            .arg(&summary.backup_file)
            .arg(&restored)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        git_in(
            &restored,
            &["cat-file", "-e", &format!("{v2_hash}^{{commit}}")]
        )
        .0
    );

    // Old and new snapshots can still be restored, and work continues normally.
    rollback_game_to_commit(
        &mut cfg,
        id,
        &Revision::new(&oldest.commit_hash),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&file), "v1 before the boss");
    rollback_game_to_commit(
        &mut cfg,
        id,
        &Revision::new(&after[0].commit_hash),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&file), "v5 newest");
    snapshot(
        &mut cfg,
        id.as_str(),
        &file,
        "v6 after compaction",
        None,
        RemoteMode::LocalOnly,
    );
    assert_eq!(
        read(&cfg.local_repo_path.join("steam/long_game/slot.sav")),
        "v6 after compaction"
    );

    // Compacting again with nothing new to fold is a no-op.
    assert!(
        compact_snapshot_history_before(&mut cfg, cutoff, RemoteMode::LocalOnly)
            .unwrap()
            .is_none()
    );
}

#[test]
fn other_pcs_switch_to_the_compacted_history_and_keep_their_unsent_saves() {
    use save_game_manager::sync_engine::compact_snapshot_history_before;
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut desk = machine(tmp.path(), "desk", Some(&remote));
    let mut laptop = machine(tmp.path(), "laptop", Some(&remote));
    let (desk_a, desk_b) = (tmp.path().join("desk/a"), tmp.path().join("desk/b"));
    let (lap_a, lap_b) = (tmp.path().join("laptop/a"), tmp.path().join("laptop/b"));
    desk.games.push(game("Alpha", desk_a.clone()));
    desk.games.push(game("Beta", desk_b.clone()));
    laptop.games.push(game("Alpha", lap_a.clone()));
    laptop.games.push(game("Beta", lap_b.clone()));

    // Shared starting point.
    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "alpha 1",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:beta",
        &desk_b.join("s.sav"),
        "beta 1",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "alpha 2",
        None,
        RemoteMode::PushAndPull,
    );
    sync(&mut laptop, "steam:alpha");
    sync(&mut laptop, "steam:beta");
    assert_eq!(read(&lap_a.join("s.sav")), "alpha 2");
    let old_root = git_in(
        &desk.local_repo_path,
        &["rev-list", "--max-parents=0", "HEAD"],
    )
    .1;

    // The laptop plays Beta offline; the desk plays Alpha, then compacts and uploads.
    snapshot(
        &mut laptop,
        "steam:beta",
        &lap_b.join("s.sav"),
        "beta 2 from the laptop",
        None,
        RemoteMode::LocalOnly,
    );
    let cutoff = pause_past_one_second();
    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "alpha 3 from the desk",
        None,
        RemoteMode::PushAndPull,
    );
    let summary =
        compact_snapshot_history_before(&mut desk, cutoff, RemoteMode::PushAndPull)
            .unwrap()
            .unwrap();
    assert_eq!(summary.uploaded, Some(true), "{:?}", summary.upload_error);
    let desk_history = git_in(&desk.local_repo_path, &["rev-list", "HEAD"]).1;
    assert!(
        !desk_history.contains(&old_root),
        "the desk no longer has the old history"
    );

    // The laptop syncs: it moves onto the compacted history, gets the desk's Alpha, keeps its Beta.
    let out = sync_games(
        &mut laptop,
        &[GameId::new("steam:alpha"), GameId::new("steam:beta")],
        SyncOptions {
            remote: RemoteMode::PushAndPull,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.conflicts.is_empty(), "{:?}", out.conflicts);
    assert_eq!(read(&lap_a.join("s.sav")), "alpha 3 from the desk");
    assert_eq!(read(&lap_b.join("s.sav")), "beta 2 from the laptop");
    let lap_history = git_in(&laptop.local_repo_path, &["rev-list", "HEAD"]).1;
    assert!(
        !lap_history.contains(&old_root),
        "the old history was not glued back on"
    );
    assert!(out.pushed_to_remote, "{:?}", out.push_error);

    // And the desk receives the laptop's Beta through an ordinary sync, still without old history.
    sync(&mut desk, "steam:beta");
    assert_eq!(read(&desk_b.join("s.sav")), "beta 2 from the laptop");
    let remote_history = git_in(&remote, &["rev-list", "--all"]).1;
    assert!(
        !remote_history.contains(&old_root),
        "the cloud copy holds only the compacted history"
    );
}

#[test]
fn compaction_does_not_overwrite_saves_uploaded_meanwhile_by_another_pc() {
    use save_game_manager::sync_engine::compact_snapshot_history_before;
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut desk = machine(tmp.path(), "desk", Some(&remote));
    let mut laptop = machine(tmp.path(), "laptop", Some(&remote));
    let (desk_a, desk_b) = (tmp.path().join("desk/a"), tmp.path().join("desk/b"));
    let (lap_a, lap_b) = (tmp.path().join("laptop/a"), tmp.path().join("laptop/b"));
    desk.games.push(game("Alpha", desk_a.clone()));
    desk.games.push(game("Beta", desk_b.clone()));
    laptop.games.push(game("Alpha", lap_a.clone()));
    laptop.games.push(game("Beta", lap_b.clone()));

    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "alpha 1",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:beta",
        &desk_b.join("s.sav"),
        "beta 1",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "alpha 2",
        None,
        RemoteMode::PushAndPull,
    );
    sync(&mut laptop, "steam:alpha");
    sync(&mut laptop, "steam:beta");
    let old_root = git_in(
        &desk.local_repo_path,
        &["rev-list", "--max-parents=0", "HEAD"],
    )
    .1;
    let cutoff = pause_past_one_second();

    // The desk compacts without reaching the cloud (offline)...
    assert_eq!(
        compact_snapshot_history_before(&mut desk, cutoff, RemoteMode::LocalOnly)
            .unwrap()
            .unwrap()
            .uploaded,
        None
    );
    // ...while the laptop uploads a new Beta on top of the old history.
    snapshot(
        &mut laptop,
        "steam:beta",
        &lap_b.join("s.sav"),
        "beta 2 uploaded by the laptop",
        None,
        RemoteMode::PushAndPull,
    );

    // Back online, the desk must take the laptop's Beta before replacing the cloud history.
    let out = sync_games(
        &mut desk,
        &[GameId::new("steam:alpha"), GameId::new("steam:beta")],
        SyncOptions {
            remote: RemoteMode::PushAndPull,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(out.conflicts.is_empty(), "{:?}", out.conflicts);
    assert!(out.pushed_to_remote, "{:?}", out.push_error);
    assert_eq!(read(&desk_b.join("s.sav")), "beta 2 uploaded by the laptop");
    assert!(
        !git_in(&remote, &["rev-list", "--all"])
            .1
            .contains(&old_root)
    );

    // The laptop then follows onto the compacted history with nothing lost.
    sync(&mut laptop, "steam:alpha");
    assert_eq!(read(&lap_b.join("s.sav")), "beta 2 uploaded by the laptop");
    assert!(
        !git_in(&laptop.local_repo_path, &["rev-list", "HEAD"])
            .1
            .contains(&old_root)
    );
}

// ---- Registry saves ---------------------------------------------------------------------

/// Points SaveVault's own data folder at a temporary place for this test binary.
fn isolated_data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir()
            .join(format!("savevault-test-data-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        #[allow(unsafe_code)]
        // SAFETY: Called once inside OnceLock before any test thread reads SAVEVAULT_DATA_DIR.
        unsafe {
            std::env::set_var("SAVEVAULT_DATA_DIR", &dir)
        };
        dir
    })
    .clone()
}

const PREFIX_USER_REG: &str = "WINE REGISTRY Version 2\n;; All keys relative to \\\\User\\\\S-1-5-21-0-0-0-1000\n\n#arch=win64\n\n[Software\\\\Elsewhere] 1700000001\n\"Other\"=\"untouched\"\n\n[Software\\\\Vendor\\\\RegGame] 1700000002\n\"Level\"=dword:00000003\n\n";

#[test]
fn default_db_dir_honors_savevault_data_dir_env_var() {
    let data = isolated_data_dir();
    let db_dir = save_game_manager::detect::db::default_db_dir();
    assert!(
        db_dir.starts_with(&data),
        "expected {} to sit inside SAVEVAULT_DATA_DIR {}",
        db_dir.display(),
        data.display()
    );
}

#[test]
fn registry_saves_in_a_wine_prefix_are_snapshotted_and_restored() {
    let data = isolated_data_dir();
    let tmp = TempDir::new().unwrap();
    let prefix = tmp.path().join("pfx");
    fs::create_dir_all(prefix.join("drive_c")).unwrap();
    fs::write(prefix.join("user.reg"), PREFIX_USER_REG).unwrap();
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "file save 1");

    let mut cfg = machine(tmp.path(), "solo", None);
    let mut entry = game("Reg Game", saves.clone());
    entry.prefix_dir = Some(prefix.clone());
    entry.registry_keys = vec!["HKEY_CURRENT_USER/Software/Vendor/RegGame".to_string()];
    save_game_manager::registry::ensure_registry_root(&mut entry);
    assert!(
        entry
            .extra_roots
            .iter()
            .any(|r| r.id == "registry" && r.path.starts_with(&data))
    );
    cfg.games.push(entry);
    let id = &GameId::new("steam:reg_game");

    // The first snapshot holds the game's registry keys next to its files.
    let first = sync(&mut cfg, id.as_str());
    assert_eq!(first.uploaded, vec![id]);
    let stored = cfg
        .local_repo_path
        .join("steam/reg_game")
        .join(ROOTS_DIR)
        .join("registry/user.reg.sections");
    let stored_text = read(&stored);
    assert!(stored_text.contains("\"Level\"=dword:00000003"));
    assert!(
        !stored_text.contains("Elsewhere"),
        "only this game's keys are stored"
    );
    let first_commit = list_snapshots(&cfg, id, "", 10).unwrap()[0]
        .commit_hash
        .clone();

    // Playing changes only the registry: that alone is a new snapshot.
    fs::write(
        prefix.join("user.reg"),
        PREFIX_USER_REG.replace("00000003", "00000009"),
    )
    .unwrap();
    let second = sync(&mut cfg, id.as_str());
    assert_eq!(
        second.uploaded,
        vec![id],
        "a registry-only change is noticed"
    );
    assert!(read(&stored).contains("00000009"));

    // Going back to the first snapshot rewinds the registry keys of the game, nothing else.
    rollback_game_to_commit(
        &mut cfg,
        id,
        &Revision::new(&first_commit),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    let live = read(&prefix.join("user.reg"));
    assert!(live.contains("\"Level\"=dword:00000003"));
    assert!(live.contains("\"Other\"=\"untouched\""));
    assert_eq!(read(&saves.join("slot.sav")), "file save 1");
}

// ---- Title matching and secondary manifests ---------------------------------------------

#[test]
fn nearly_identical_titles_match_but_ambiguous_or_short_ones_do_not() {
    let db = SaveDb::from_manifest_yaml(
        br#"
Hollow Knight:
  files:
    <winLocalAppDataLow>/Team Cherry/Hollow Knight: { tags: [save] }
"Hollow Knight: Silksong":
  files:
    <winLocalAppDataLow>/Team Cherry/Silksong: { tags: [save] }
Final Fantasy VI:
  files:
    <winDocuments>/FF6: { tags: [save] }
Final Fantasy VIII:
  files:
    <winDocuments>/FF8: { tags: [save] }
Doom:
  files:
    <base>/saves: { tags: [save] }
"#,
    )
    .unwrap();
    let title = |name: &str| db.by_title_fuzzy(name).map(|g| g.title.clone());

    // A typo or a dropped letter still finds the game.
    assert_eq!(title("Hollow Knigth").as_deref(), Some("Hollow Knight"));
    assert_eq!(title("Holow Knight").as_deref(), Some("Hollow Knight"));
    // Two different games are about equally close: no guess is made.
    assert_eq!(title("Final Fantasy VII"), None);
    // Too short to tell apart from other four-letter titles.
    assert_eq!(title("Room"), None);
    // Nothing remotely like it.
    assert_eq!(title("Completely Different Game"), None);
}

#[test]
fn a_manifest_shipped_with_the_game_says_where_its_saves_are() {
    let tmp = TempDir::new().unwrap();
    let install = tmp.path().join("games/Indie Thing");
    write(&install.join("userdata/profile1.dat"), "progress");
    write(&install.join("bin/game.bin"), "x");
    write(
        &install.join(".ludusavi.yaml"),
        "Indie Thing:\n  files:\n    <base>/userdata:\n      tags: [save]\n",
    );
    let mut entry = game("Indie Thing", PathBuf::new());
    entry.install_dir = Some(install.clone());
    entry.provider = Provider::Other;

    // No main database at all: the game's own manifest is enough.
    let det = detect_game(&entry, None);
    assert_eq!(det.info.source, DetectionSource::Database);
    assert_eq!(
        det.saves.first().map(|r| r.path.clone()),
        Some(install.join("userdata"))
    );

    // And it wins over a main database entry that points somewhere else.
    let main = SaveDb::from_manifest_yaml(
        b"Indie Thing:\n  files:\n    <base>/wrong: { tags: [save] }\n",
    )
    .unwrap();
    let det = detect_game(&entry, Some(&main));
    assert_eq!(
        det.saves.first().map(|r| r.path.clone()),
        Some(install.join("userdata"))
    );
}

#[test]
fn games_tracking_the_same_whole_folder_are_reported() {
    use save_game_manager::sync_engine::shared_save_folders;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let shared = tmp.path().join("emulator/saves");
    write(&shared.join("a.sav"), "a");
    let own = tmp.path().join("own");
    write(&own.join("x.sav"), "x");

    cfg.games.push(game("First", shared.clone()));
    cfg.games.push(game("Second", shared.clone()));
    cfg.games.push(game("Third", own));
    let found = shared_save_folders(&cfg);
    assert_eq!(found.len(), 1);
    assert!(found[0].folder.ends_with("emulator/saves"));
    assert_eq!(found[0].games, ["First (Steam)", "Second (Steam)"]);
    // Each game can be marked: the first two are involved, the third is not.
    assert!(found[0].involves(&cfg.games[0].id) && found[0].involves(&cfg.games[1].id));
    assert!(!found[0].involves(&cfg.games[2].id));

    // Limiting one of them to its own files resolves it.
    cfg.games[1].sync_selection =
        SyncSelectionMode::SelectedFiles(vec!["second_*".to_string()]);
    assert!(shared_save_folders(&cfg).is_empty());

    // The same game owned on two stores, set to share saves, is intended.
    cfg.games[1].sync_selection = SyncSelectionMode::EntireFolder;
    cfg.games[1].name = "First".to_string();
    cfg.games[1].game_slug = "first".to_string();
    cfg.games[1].id = GameId::new("gog:first");
    cfg.games[1].provider = Provider::Gog;
    cfg.games[0].sync_across_providers = true;
    cfg.games[1].sync_across_providers = true;
    assert!(shared_save_folders(&cfg).is_empty());
}

// ---- Symbolic links ---------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn symbolic_links_in_a_save_folder_are_followed_without_looping() {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    let elsewhere = tmp.path().join("other-drive");
    write(&saves.join("plain.sav"), "plain 1");
    write(&elsewhere.join("linked.sav"), "linked file 1");
    write(&elsewhere.join("slots/slot1.sav"), "linked folder 1");
    symlink(elsewhere.join("linked.sav"), saves.join("linked.sav")).unwrap();
    symlink(elsewhere.join("slots"), saves.join("slots")).unwrap();
    symlink(&saves, saves.join("loop")).unwrap(); // points back at its own parent
    symlink(tmp.path().join("gone"), saves.join("broken.sav")).unwrap();
    cfg.games.push(game("Linky", saves.clone()));
    let id = &GameId::new("steam:linky");

    // Everything reachable is saved once; the loop and the dead link do not hang or abort.
    let first = sync(&mut cfg, id.as_str());
    assert_eq!(first.uploaded, vec![id]);
    let stored = cfg.local_repo_path.join("steam/linky");
    assert_eq!(read(&stored.join("plain.sav")), "plain 1");
    assert_eq!(read(&stored.join("linked.sav")), "linked file 1");
    assert_eq!(read(&stored.join("slots/slot1.sav")), "linked folder 1");
    assert!(
        !stored.join("loop").exists(),
        "the loop is not descended into"
    );
    assert!(!stored.join("broken.sav").exists());
    assert!(
        first
            .warnings
            .iter()
            .any(|w| w.message.contains("no longer exists")),
        "the dead link is reported: {:?}",
        first
            .warnings
            .iter()
            .map(|w| &w.message)
            .collect::<Vec<_>>()
    );
    let first_commit = list_snapshots(&cfg, id, "", 10).unwrap()[0]
        .commit_hash
        .clone();

    // A change behind a link is noticed like any other.
    write(
        &elsewhere.join("slots/slot1.sav"),
        "linked folder 2 (longer)",
    );
    write(&elsewhere.join("linked.sav"), "linked file 2 (longer)");
    assert_eq!(sync(&mut cfg, id.as_str()).uploaded, vec![id]);

    // Restoring writes through the links: the real files change, the links stay links.
    rollback_game_to_commit(
        &mut cfg,
        id,
        &Revision::new(&first_commit),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&elsewhere.join("linked.sav")), "linked file 1");
    assert_eq!(read(&elsewhere.join("slots/slot1.sav")), "linked folder 1");
    assert!(
        fs::symlink_metadata(saves.join("linked.sav"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::symlink_metadata(saves.join("slots"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn secrets_never_show_in_debug_output() {
    let auth = AuthMethod::PersonalAccessToken {
        token: Secret::new("ghp_topsecret"),
        github_username: "someone".to_string(),
    };
    let printed = format!("{auth:?}");
    assert!(!printed.contains("ghp_topsecret"), "{printed}");
    assert!(printed.contains("Secret(***)"), "{printed}");
}

#[test]
fn game_ids_serialize_as_plain_strings() {
    let id = GameId::for_slug(save_game_manager::models::Provider::Steam, "elden_ring");
    assert_eq!(id, "steam:elden_ring");
    assert_eq!(
        serde_json::to_value(&id).unwrap(),
        serde_json::json!("steam:elden_ring")
    );
    let back: GameId =
        serde_json::from_value(serde_json::json!("steam:elden_ring")).unwrap();
    assert_eq!(back, id);

    // A whole config round-trips with the same id text it was written with.
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    let mut cfg = default_config();
    cfg.games.push(GameEntry {
        id: id.clone(),
        name: "Elden Ring".into(),
        ..Default::default()
    });
    cfg.ignored_game_ids.push(GameId::new("gog:skipped"));
    save_config(&path, &cfg).unwrap();
    let written = fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("\"id\": \"steam:elden_ring\""),
        "{written}"
    );
    assert!(written.contains("\"gog:skipped\""), "{written}");
    let loaded = load_config(&path).unwrap();
    assert_eq!(loaded.games[0].id, id);
    assert_eq!(loaded.ignored_game_ids, vec![GameId::new("gog:skipped")]);
}

#[test]
fn unknown_provider_name_reads_as_other() {
    use save_game_manager::models::Provider;
    let known: Provider =
        serde_json::from_value(serde_json::json!("EpicGames")).unwrap();
    assert_eq!(known, Provider::EpicGames);
    let future: Provider =
        serde_json::from_value(serde_json::json!("FutureStore")).unwrap();
    assert_eq!(future, Provider::Other);
    for provider in Provider::all() {
        let round_trip: Provider =
            serde_json::from_value(serde_json::to_value(provider).unwrap()).unwrap();
        assert_eq!(
            round_trip, *provider,
            "every known store reads back as itself"
        );
    }
}

#[test]
fn config_with_unknown_provider_loads_without_archiving() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.json");
    let mut cfg = default_config();
    cfg.games.push(GameEntry {
        id: GameId::new("futurestore:space_game"),
        name: "Space Game".into(),
        ..Default::default()
    });
    save_config(&path, &cfg).unwrap();
    let written = fs::read_to_string(&path)
        .unwrap()
        .replace("\"provider\": \"Steam\"", "\"provider\": \"FutureStore\"");
    fs::write(&path, written).unwrap();

    let loaded = load_config(&path)
        .expect("a newer store name must not make the config unreadable");
    let game = loaded
        .games
        .iter()
        .find(|g| g.id == "futurestore:space_game")
        .unwrap();
    assert_eq!(game.provider, save_game_manager::models::Provider::Other);
    let archived = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains("unreadable"));
    assert!(!archived);
}

#[test]
fn catalog_with_unknown_provider_is_still_adopted() {
    use save_game_manager::sync_engine::{adopt_catalog, read_repo_metadata_manifest};
    let tmp = tempfile::TempDir::new().unwrap();
    let manifest = serde_json::json!({
        "version": 1,
        "separate_folder_per_provider": true,
        "games": [{
            "id": "futurestore:space_game",
            "name": "Space Game",
            "game_slug": "space_game",
            "provider": "FutureStore",
            "app_id": null,
            "repo_subpath": "futurestore/space_game",
            "sync_selection": "EntireFolder",
            "sync_across_providers": false,
            "active_save_label": null
        }],
        "save_state_labels": []
    });
    fs::write(
        tmp.path().join("sgm_repo_metadata.json"),
        manifest.to_string(),
    )
    .unwrap();

    let catalog = read_repo_metadata_manifest(tmp.path()).expect("catalog is readable");
    let mut cfg = default_config();
    let added = adopt_catalog(&mut cfg, &catalog);
    assert_eq!(added, vec![GameId::new("futurestore:space_game")]);
}

fn turn_store_off(cfg: &mut AppConfig, provider: Provider) {
    let library = cfg
        .provider_libraries
        .iter_mut()
        .find(|l| l.provider == provider)
        .unwrap();
    library.enabled = false;
}

fn sync_with(
    cfg: &mut AppConfig,
    id: &str,
    store_pause: save_game_manager::sync_engine::StorePause,
) -> save_game_manager::sync_engine::SyncOutcome {
    sync_games(
        cfg,
        &[GameId::new(id)],
        SyncOptions {
            remote: cfg.remote_mode(),
            store_pause,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn store_state_follows_library_checkbox() {
    let mut cfg = default_config();
    assert_eq!(cfg.store_state(Provider::Steam), StoreState::On);
    turn_store_off(&mut cfg, Provider::Steam);
    assert_eq!(cfg.store_state(Provider::Steam), StoreState::Off);
    cfg.provider_libraries
        .retain(|l| l.provider != Provider::Humble);
    assert_eq!(
        cfg.store_state(Provider::Humble),
        StoreState::On,
        "a store missing from the list counts as on"
    );
}

#[test]
fn automatic_pass_skips_games_of_a_turned_off_store() {
    use save_game_manager::sync_engine::StorePause;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let dir = tmp.path().join("saves");
    write(&dir.join("slot.sav"), "v1");
    cfg.games.push(game("Paused Game", dir.clone()));
    turn_store_off(&mut cfg, Provider::Steam);

    let automatic = sync_with(&mut cfg, "steam:paused_game", StorePause::Respect);
    assert!(automatic.uploaded.is_empty());
    let (id, why) = &automatic.skipped[0];
    assert_eq!(id, "steam:paused_game");
    assert_eq!(why, &SkipReason::StoreTurnedOff(Provider::Steam));
    assert!(
        !why.needs_attention(),
        "a paused store is the user's choice, not a problem"
    );
    assert!(why.to_string().contains("Steam is turned off"), "{why}");

    let explicit = sync_with(&mut cfg, "steam:paused_game", StorePause::Ignore);
    assert_eq!(
        explicit.uploaded,
        vec!["steam:paused_game"],
        "an explicit action still backs it up"
    );
}

#[test]
fn rollback_of_a_paused_game_still_records_its_snapshot() {
    use save_game_manager::sync_engine::StorePause;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let dir = tmp.path().join("saves");
    write(&dir.join("slot.sav"), "v1");
    cfg.games.push(game("Rolled Game", dir.clone()));
    let id = GameId::new("steam:rolled_game");
    sync_with(&mut cfg, id.as_str(), StorePause::Ignore);
    write(&dir.join("slot.sav"), "v2");
    sync_with(&mut cfg, id.as_str(), StorePause::Ignore);
    let first = list_snapshots(&cfg, &id, "", 10)
        .unwrap()
        .last()
        .unwrap()
        .commit_hash
        .clone();
    turn_store_off(&mut cfg, Provider::Steam);

    rollback_game_to_commit(
        &mut cfg,
        &id,
        &Revision::new(&first),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert_eq!(read(&dir.join("slot.sav")), "v1");
    assert_eq!(
        list_snapshots(&cfg, &id, "", 10).unwrap().len(),
        3,
        "the rollback is recorded as a snapshot"
    );
}

#[test]
fn cloud_saves_are_not_restored_into_a_paused_game() {
    use save_game_manager::sync_engine::StorePause;
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "a", Some(&remote));
    let mut b = machine(tmp.path(), "b", Some(&remote));
    let a_dir = tmp.path().join("a/saves");
    let b_dir = tmp.path().join("b/saves");
    write(&a_dir.join("slot.sav"), "v1 from a");
    a.games.push(game("Shared Game", a_dir.clone()));
    b.games.push(game("Shared Game", b_dir.clone()));
    sync_with(&mut a, "steam:shared_game", StorePause::Respect);
    let first = sync_with(&mut b, "steam:shared_game", StorePause::Respect);
    assert_eq!(
        first.downloaded,
        vec!["steam:shared_game"],
        "setup: b starts in step with a"
    );
    write(&a_dir.join("slot.sav"), "v2 from a");
    sync_with(&mut a, "steam:shared_game", StorePause::Respect);

    turn_store_off(&mut b, Provider::Steam);
    let paused = sync_with(&mut b, "steam:shared_game", StorePause::Respect);
    assert!(paused.downloaded.is_empty());
    assert_eq!(read(&b_dir.join("slot.sav")), "v1 from a");

    b.provider_libraries
        .iter_mut()
        .for_each(|l| l.enabled = true);
    let resumed = sync_with(&mut b, "steam:shared_game", StorePause::Respect);
    assert_eq!(resumed.downloaded, vec!["steam:shared_game"]);
    assert_eq!(read(&b_dir.join("slot.sav")), "v2 from a");
}

#[test]
fn paused_game_health_is_store_paused() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("saves");
    write(&dir.join("slot.sav"), "v1");
    let g = game("Health Game", dir);
    let inputs = |store| HealthInputs {
        process: ProcessState::NotRunning,
        store,
        live: None,
    };
    assert_eq!(
        game_health(&g, inputs(StoreState::Off)),
        GameHealth::StorePaused
    );
    assert_ne!(
        game_health(&g, inputs(StoreState::On)),
        GameHealth::StorePaused
    );
}

#[test]
fn linked_copy_on_another_store_does_not_overwrite_a_paused_store() {
    use save_game_manager::sync_engine::StorePause;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let steam_dir = tmp.path().join("steam/saves");
    let gog_dir = tmp.path().join("gog/saves");
    write(&steam_dir.join("slot.sav"), "steam copy");
    write(&gog_dir.join("slot.sav"), "gog copy, newer");
    let mut steam = game("Linked Game", steam_dir.clone());
    steam.sync_across_providers = true;
    let mut gog = game("Linked Game", gog_dir);
    gog.id = GameId::new("gog:linked_game");
    gog.provider = Provider::Gog;
    gog.sync_across_providers = true;
    cfg.games.push(steam);
    cfg.games.push(gog);
    // Make the GOG copy clearly the newest.
    let older = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(steam_dir.join("slot.sav"))
        .unwrap()
        .set_modified(older)
        .unwrap();
    turn_store_off(&mut cfg, Provider::Steam);

    sync_with(&mut cfg, "gog:linked_game", StorePause::Respect);

    assert_eq!(
        read(&steam_dir.join("slot.sav")),
        "steam copy",
        "a paused store's saves are left alone"
    );
}

#[test]
fn steam_multi_account_userdata_partial_sync_and_preserves_toggles_on_rescan() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("Steam");
    let libs = fake_steam(&steam, &[("4200", "Family Co-op", "FamilyCoop")]);
    let acc1 = steam.join("userdata/111/4200/remote");
    let acc2 = steam.join("userdata/222/4200/remote");
    write(&acc1.join("slot.sav"), "alice v1");
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&acc2.join("slot.sav"), "bob v1");

    let mut cfg = machine(tmp.path(), "pc", None);
    cfg.provider_libraries = libs.clone();
    merge_scan_results(
        &mut cfg,
        scan_installed_games(&libs, None, ConfigRoots::Skip),
    );
    assert_eq!(cfg.games.len(), 1);
    let g = &cfg.games[0];
    let accounts = g.steam_account_roots();
    assert_eq!(accounts.len(), 2, "{accounts:?}");
    assert!(accounts.iter().any(|a| a.account == account("111")));
    assert!(accounts.iter().any(|a| a.account == account("222")));

    // Label globally (the 64-bit ID of 111 and the 32-bit ID of 222 name the same accounts).
    cfg.set_steam_account_label(&account("76561197960265839"), "Alice");
    cfg.set_steam_account_label(&account("222"), "Bob");
    assert_eq!(
        cfg.format_steam_account(&account("111"), None),
        "Alice (111)"
    );

    let id = cfg.games[0].id.clone();
    assert!(cfg.games[0].set_steam_account_sync(&account("222"), AccountSync::Off));

    // Sync only Alice (111): Bob (222) is excluded from the mirror.
    let first = sync(&mut cfg, id.as_str());
    assert_eq!(first.uploaded, vec![id.as_str()]);
    let snap = list_snapshots(&cfg, &id, "", 10).unwrap()[0]
        .commit_hash
        .clone();

    // Now test the reverse direction: disable the primary root (Bob 222) if primary happened to be 222,
    // or ensure Alice (111) is restored while Bob (222)'s live progress stays untouched.
    write(&acc1.join("slot.sav"), "alice v2");
    write(&acc2.join("slot.sav"), "bob local untouched");
    rollback_game_to_commit(
        &mut cfg,
        &id,
        &Revision::new(&snap),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&acc1.join("slot.sav")), "alice v1");
    assert_eq!(read(&acc2.join("slot.sav")), "bob local untouched");

    // Re-scanning preserves the disabled toggle for Bob (222) and picks up a new third account (333).
    let acc3 = steam.join("userdata/333/4200/remote");
    write(&acc3.join("slot.sav"), "charlie v1");
    let rescan = merge_scan_results(
        &mut cfg,
        scan_installed_games(&libs, None, ConfigRoots::Skip),
    );
    let after = cfg.games[0].steam_account_roots();
    assert_eq!(after.len(), 3, "{after:?}");
    assert!(
        after
            .iter()
            .find(|a| a.account == account("111"))
            .unwrap()
            .enabled
    );
    assert!(
        !after
            .iter()
            .find(|a| a.account == account("222"))
            .unwrap()
            .enabled
    );
    assert!(
        after
            .iter()
            .find(|a| a.account == account("333"))
            .unwrap()
            .enabled
    );
    let reported: Vec<(&SteamAccountId, AccountSync)> = rescan
        .account_folders_added
        .iter()
        .map(|a| (&a.account, a.sync))
        .collect();
    assert_eq!(
        reported,
        vec![(&account("333"), AccountSync::On)],
        "the scan says what it attached"
    );
}

#[test]
fn steam_multi_account_subfolders_split_label_and_partial_sync() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("Steam");
    let libs = fake_steam(&steam, &[("1245620", "ELDEN RING", "ELDEN RING")]);
    // Manifest names only the parent EldenRing folder (without `<storeUserId>`); detection
    // splits it automatically when 2+ Steam account subfolders exist underneath.
    let parent_yaml = "\"Elden Ring\":\n  files:\n    \"<winAppData>/EldenRing\":\n      tags: [save]\n      when: [{os: windows}]\n  steam: {id: 1245620}\n";
    let db = SaveDb::from_manifest_yaml(parent_yaml.as_bytes()).unwrap();
    let pfx_roaming = steam.join("steamapps/compatdata/1245620/pfx/drive_c/users/steamuser/AppData/Roaming/EldenRing");
    let acc1_dir = pfx_roaming.join("76561197960265839"); // 111
    let acc2_dir = pfx_roaming.join("76561197960265950"); // 222
    write(&acc1_dir.join("ER0000.sl2"), "111 v1");
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&acc2_dir.join("ER0000.sl2"), "222 v1");

    let mut cfg = machine(tmp.path(), "pc", None);
    cfg.provider_libraries = libs.clone();
    merge_scan_results(
        &mut cfg,
        scan_installed_games(&libs, Some(&db), ConfigRoots::Skip),
    );
    assert_eq!(cfg.games.len(), 1);
    let roots = cfg.games[0].steam_account_roots();
    assert_eq!(roots.len(), 2, "{roots:?}");

    // Disable whichever account landed as primary (222, newest) and sync only 111!
    let primary_id = cfg.games[0].primary_steam_account_id.clone().unwrap();
    let other_id = if primary_id == account("222") {
        "111"
    } else {
        "222"
    };
    assert!(cfg.games[0].set_steam_account_sync(&primary_id, AccountSync::Off));
    let id = GameId::new("steam:elden_ring");
    sync(&mut cfg, id.as_str());
    let snap = list_snapshots(&cfg, &id, "", 10).unwrap()[0]
        .commit_hash
        .clone();

    let (kept_dir, skipped_dir, expected_kept) = if other_id == "111" {
        (&acc1_dir, &acc2_dir, "111 v1")
    } else {
        (&acc2_dir, &acc1_dir, "222 v1")
    };
    write(&kept_dir.join("ER0000.sl2"), "overwrite me");
    write(&skipped_dir.join("ER0000.sl2"), "keep skipped local");
    rollback_game_to_commit(
        &mut cfg,
        &id,
        &Revision::new(&snap),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&kept_dir.join("ER0000.sl2")), expected_kept);
    assert_eq!(read(&skipped_dir.join("ER0000.sl2")), "keep skipped local");
}

#[test]
fn game_with_every_folder_switched_off_says_so() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "pc", None);
    let dir = tmp.path().join("saves");
    write(&dir.join("slot.sav"), "v1");
    let mut g = game("Quiet Game", dir);
    g.primary_root_enabled = false;
    cfg.games.push(g);

    let outcome = sync(&mut cfg, "steam:quiet_game");

    assert!(outcome.uploaded.is_empty());
    assert_eq!(
        outcome.skipped,
        vec![(GameId::new("steam:quiet_game"), SkipReason::AllFoldersOff)]
    );
    assert!(!outcome.skipped[0].1.needs_attention());
}

// ---- Full deletion of snapshots and game backups -----------------------------------------

#[test]
fn deleting_a_snapshot_purges_it_from_history_without_touching_live_saves_or_other_games()
 {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let a_dir = tmp.path().join("saves_a");
    let b_dir = tmp.path().join("saves_b");
    let a_file = a_dir.join("slot.sav");
    let b_file = b_dir.join("slot.sav");
    cfg.games.push(game("Alpha", a_dir.clone()));
    cfg.games.push(game("Beta", b_dir.clone()));
    let id_a = GameId::new("steam:alpha");

    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_file,
        "a v1",
        Some("Start"),
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_file,
        "a v2 secret",
        Some("Middle"),
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:beta",
        &b_file,
        "b v1",
        Some("BetaKeep"),
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_file,
        "a v3",
        Some("End"),
        RemoteMode::LocalOnly,
    );

    let snaps = list_snapshots(&cfg, &id_a, "", 50).unwrap();
    assert_eq!(snaps.len(), 3);
    let v2_hash = snaps[1].commit_hash.clone();
    let v2_blob = String::from_utf8_lossy(
        &Command::new("git")
            .arg("-C")
            .arg(&cfg.local_repo_path)
            .args(["rev-parse", &format!("{v2_hash}:steam/alpha/slot.sav")])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    // Delete middle snapshot (v2).
    let out = save_game_manager::sync_engine::delete_snapshot(
        &mut cfg,
        &id_a,
        "",
        &Revision::new(&v2_hash),
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert_eq!(out.remaining_snapshots, 2);
    assert!(!git_in(&cfg.local_repo_path, &["cat-file", "-e", &v2_blob]).0);
    assert_eq!(read(&a_file), "a v3", "live saves untouched");
    assert_eq!(read(&b_file), "b v1");

    // Labels for surviving snapshots of both games still resolve cleanly.
    let snaps_after = list_snapshots(&cfg, &id_a, "", 50).unwrap();
    assert_eq!(snaps_after.len(), 2);
    assert_eq!(snaps_after[0].label.as_deref(), Some("End"));
    assert_eq!(snaps_after[1].label.as_deref(), Some("Start"));
    assert_eq!(
        list_snapshots(&cfg, &GameId::new("steam:beta"), "", 50).unwrap()[0]
            .label
            .as_deref(),
        Some("BetaKeep")
    );

    // Delete latest snapshot (v3): live files on disk ("a v3") stay intact and are NOT overwritten
    // by "a v1" on the next sync!
    let latest_hash = snaps_after[0].commit_hash.clone();
    let out_latest = save_game_manager::sync_engine::delete_snapshot(
        &mut cfg,
        &id_a,
        "",
        &Revision::new(&latest_hash),
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert_eq!(out_latest.remaining_snapshots, 1);
    assert_eq!(read(&a_file), "a v3");
    let live = live_state(&cfg, &cfg.games[0]);
    assert_eq!(
        game_health(
            &cfg.games[0],
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: Some(&live)
            }
        ),
        GameHealth::ChangesPending
    );
    let sync_after = sync(&mut cfg, "steam:alpha");
    assert_eq!(sync_after.uploaded, vec!["steam:alpha"]);
    assert_eq!(read(&a_file), "a v3");

    // Delete all remaining snapshots one by one -> health becomes NeverBackedUp.
    for snap in list_snapshots(&cfg, &id_a, "", 50).unwrap() {
        save_game_manager::sync_engine::delete_snapshot(
            &mut cfg,
            &id_a,
            "",
            &Revision::new(&snap.commit_hash),
            RemoteMode::LocalOnly,
        )
        .unwrap();
    }
    assert!(list_snapshots(&cfg, &id_a, "", 50).unwrap().is_empty());
    assert_eq!(read(&a_file), "a v3");
    let live = live_state(&cfg, &cfg.games[0]);
    assert_eq!(
        game_health(
            &cfg.games[0],
            HealthInputs {
                process: ProcessState::NotRunning,
                store: StoreState::On,
                live: Some(&live)
            }
        ),
        GameHealth::NeverBackedUp
    );
}

#[test]
fn deleting_a_snapshot_syncs_cleanly_to_another_pc() {
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut desk = machine(tmp.path(), "desk", Some(&remote));
    let mut laptop = machine(tmp.path(), "laptop", Some(&remote));
    let (desk_a, desk_b) = (tmp.path().join("desk/a"), tmp.path().join("desk/b"));
    let (lap_a, lap_b) = (tmp.path().join("laptop/a"), tmp.path().join("laptop/b"));
    desk.games.push(game("Alpha", desk_a.clone()));
    desk.games.push(game("Beta", desk_b.clone()));
    laptop.games.push(game("Alpha", lap_a.clone()));
    laptop.games.push(game("Beta", lap_b.clone()));

    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "a1",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "a2 delete me",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:alpha",
        &desk_a.join("s.sav"),
        "a3",
        None,
        RemoteMode::PushAndPull,
    );
    snapshot(
        &mut desk,
        "steam:beta",
        &desk_b.join("s.sav"),
        "b1",
        None,
        RemoteMode::PushAndPull,
    );
    sync(&mut laptop, "steam:alpha");
    sync(&mut laptop, "steam:beta");

    // Laptop makes offline progress on Beta while Desk deletes the middle snapshot of Alpha.
    snapshot(
        &mut laptop,
        "steam:beta",
        &lap_b.join("s.sav"),
        "b2 from laptop",
        None,
        RemoteMode::LocalOnly,
    );
    let mid = list_snapshots(&desk, &GameId::new("steam:alpha"), "", 50).unwrap()[1]
        .commit_hash
        .clone();
    let out = save_game_manager::sync_engine::delete_snapshot(
        &mut desk,
        &GameId::new("steam:alpha"),
        "",
        &Revision::new(&mid),
        RemoteMode::PushAndPull,
    )
    .unwrap();
    assert_eq!(out.uploaded, Some(true), "{:?}", out.upload_error);

    let lap_sync = sync_games(
        &mut laptop,
        &[GameId::new("steam:alpha"), GameId::new("steam:beta")],
        SyncOptions {
            remote: RemoteMode::PushAndPull,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(lap_sync.conflicts.is_empty(), "{:?}", lap_sync.conflicts);
    assert!(lap_sync.pushed_to_remote, "{:?}", lap_sync.push_error);
    assert_eq!(read(&lap_a.join("s.sav")), "a3");
    assert_eq!(read(&lap_b.join("s.sav")), "b2 from laptop");
    assert!(
        !git_in(
            &laptop.local_repo_path,
            &["cat-file", "-e", &format!("{mid}^{{commit}}")]
        )
        .0
    );
}

#[test]
fn purging_a_game_backup_erases_history_safety_zips_and_trials_while_preserving_live_saves()
 {
    use save_game_manager::sync_engine::{GameTracking, purge_game_backups};

    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let a_dir = tmp.path().join("saves_a");
    let b_dir = tmp.path().join("saves_b");
    write(&a_dir.join("slot.sav"), "alpha v1");
    write(&b_dir.join("slot.sav"), "beta v1");
    cfg.games.push(game("Alpha", a_dir.clone()));
    cfg.games.push(game("Beta", b_dir.clone()));
    let id_a = GameId::new("steam:alpha");

    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_dir.join("slot.sav"),
        "alpha v1",
        Some("L1"),
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_dir.join("slot.sav"),
        "alpha v2",
        Some("L2"),
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:beta",
        &b_dir.join("slot.sav"),
        "beta v1",
        Some("BK"),
        RemoteMode::LocalOnly,
    );

    // Create a profile, a safety backup zip, and a finished trial for Alpha.
    create_profile(&mut cfg, &id_a, "Alt", "", ProfileStart::CopyOfCurrent).unwrap();
    let oldest = list_snapshots(&cfg, &id_a, "", 50)
        .unwrap()
        .last()
        .unwrap()
        .commit_hash
        .clone();
    rollback_game_to_commit(
        &mut cfg,
        &id_a,
        &Revision::new(&oldest),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert!(!list_safety_backups(&cfg, &cfg.games[0]).is_empty());

    let trial_snap = list_snapshots(&cfg, &id_a, "", 50).unwrap()[0]
        .commit_hash
        .clone();
    save_game_manager::trial::start_trial(
        &mut cfg,
        &id_a,
        &Revision::new(&trial_snap),
        save_game_manager::trial::TrialOptions {
            revert: save_game_manager::models::TrialRevert::Manual,
            track_changes: true,
            source_label: "Trial".into(),
        },
    )
    .unwrap();
    write(&a_dir.join("slot.sav"), "during trial");
    save_game_manager::trial::end_trial(
        &mut cfg,
        &id_a,
        save_game_manager::trial::TrialEnd::Revert,
        save_game_manager::trial::RunningGuard::IgnoreRunning,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert_eq!(cfg.games[0].trial_history.len(), 1);

    let secret_blob = String::from_utf8_lossy(
        &Command::new("git")
            .arg("-C")
            .arg(&cfg.local_repo_path)
            .args(["rev-parse", "HEAD:steam/alpha/slot.sav"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    // 1. Purge keeping the game tracked: all backups erased, live saves preserved, can re-backup.
    write(&a_dir.join("slot.sav"), "live progress kept");
    let outcome = purge_game_backups(
        &mut cfg,
        &id_a,
        GameTracking::KeepTracked,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(outcome.purged_from_git);
    assert!(outcome.safety_backups_deleted >= 1);
    assert_eq!(outcome.trials_deleted, 1);
    assert!(!outcome.removed_from_config);
    assert_eq!(read(&a_dir.join("slot.sav")), "live progress kept");
    assert_eq!(read(&b_dir.join("slot.sav")), "beta v1");
    assert!(!git_in(&cfg.local_repo_path, &["cat-file", "-e", &secret_blob]).0);
    assert!(list_snapshots(&cfg, &id_a, "", 50).unwrap().is_empty());
    assert!(list_safety_backups(&cfg, &cfg.games[0]).is_empty());
    assert!(cfg.games[0].trial_history.is_empty());
    assert!(cfg.games[0].profiles.is_empty());

    // A fresh snapshot works afterwards; Beta remained untouched throughout.
    assert_eq!(sync(&mut cfg, "steam:alpha").uploaded, vec!["steam:alpha"]);
    assert_eq!(
        list_snapshots(&cfg, &GameId::new("steam:beta"), "", 50)
            .unwrap()
            .len(),
        1
    );

    // 2. Purge and remove game completely.
    let removed = purge_game_backups(
        &mut cfg,
        &id_a,
        GameTracking::RemoveGame,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    assert!(removed.removed_from_config);
    assert!(!cfg.games.iter().any(|g| g.id == id_a));
    assert!(cfg.ignored_game_ids.contains(&id_a));
    assert_eq!(read(&a_dir.join("slot.sav")), "live progress kept");
    assert!(!cfg.local_repo_path.join("steam/alpha").exists());
}

#[test]
fn purging_a_game_backup_syncs_to_cloud_and_pauses_other_pc() {
    use save_game_manager::sync_engine::{GameTracking, purge_game_backups};

    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut a = machine(tmp.path(), "a", Some(&remote));
    let mut b = machine(tmp.path(), "b", Some(&remote));
    let a_dir = tmp.path().join("a/saves");
    let b_dir = tmp.path().join("b/saves");
    write(&a_dir.join("s.sav"), "data");
    a.games.push(game("Gone", a_dir.clone()));
    fs::create_dir_all(&b_dir).unwrap();
    b.games.push(game("Gone", b_dir.clone()));
    sync(&mut a, "steam:gone");
    sync(&mut b, "steam:gone");

    let old_commit = list_snapshots(&a, &GameId::new("steam:gone"), "", 50).unwrap()[0]
        .commit_hash
        .clone();
    let out = purge_game_backups(
        &mut a,
        &GameId::new("steam:gone"),
        GameTracking::RemoveGame,
        RemoteMode::PushAndPull,
    )
    .unwrap();
    assert_eq!(out.uploaded, Some(true), "{:?}", out.upload_error);

    // The remote branch history has zero commits touching steam/gone.
    let remote_gone = Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["log", "--all", "--format=%H", "--", "steam/gone"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&remote_gone.stdout)
            .trim()
            .is_empty()
    );

    // Machine B syncs: adopts purged history, pauses game, preserves live save on disk.
    let sync_b = sync(&mut b, "steam:gone");
    assert!(sync_b.downloaded.is_empty() && sync_b.uploaded.is_empty());
    assert_eq!(read(&b_dir.join("s.sav")), "data");
    assert!(!b.games[0].enabled);
    assert!(
        !git_in(
            &b.local_repo_path,
            &["cat-file", "-e", &format!("{old_commit}^{{commit}}")]
        )
        .0
    );
}

#[test]
fn storage_stats_report_snapshots_and_safety_backups_per_game() {
    use save_game_manager::sync_engine::{
        GameTracking, compute_game_storage_stats, purge_game_backups,
    };

    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let a_dir = tmp.path().join("alpha");
    let b_dir = tmp.path().join("beta");
    cfg.games.push(game("Alpha", a_dir.clone()));
    cfg.games.push(game("Beta", b_dir.clone()));
    let id_a = GameId::new("steam:alpha");
    let id_b = GameId::new("steam:beta");

    let initial = compute_game_storage_stats(&cfg);
    assert_eq!(initial[&id_a].vault_bytes(), 0);
    assert_eq!(initial[&id_b].vault_bytes(), 0);

    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_dir.join("slot.sav"),
        "alpha snapshot one content",
        None,
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:alpha",
        &a_dir.join("slot.sav"),
        "alpha snapshot two with different content",
        None,
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:beta",
        &b_dir.join("slot.sav"),
        "beta snapshot one",
        None,
        RemoteMode::LocalOnly,
    );

    let after_sync = compute_game_storage_stats(&cfg);
    assert_eq!(after_sync[&id_a].snapshot_count, 2);
    assert!(after_sync[&id_a].snapshot_bytes > 0);
    assert!(after_sync[&id_a].snapshot_raw_bytes > 0);
    assert_eq!(after_sync[&id_a].safety_count, 0);
    assert_eq!(after_sync[&id_b].snapshot_count, 1);
    assert!(after_sync[&id_b].snapshot_bytes > 0);
    assert!(after_sync[&id_b].snapshot_raw_bytes > 0);

    // Rollback Alpha creates a safety backup zip only for Alpha.
    let oldest = list_snapshots(&cfg, &id_a, "", 50)
        .unwrap()
        .last()
        .unwrap()
        .commit_hash
        .clone();
    rollback_game_to_commit(
        &mut cfg,
        &id_a,
        &Revision::new(oldest),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    let after_rollback = compute_game_storage_stats(&cfg);
    assert_eq!(after_rollback[&id_a].safety_count, 1);
    assert!(after_rollback[&id_a].safety_bytes > 0);
    assert_eq!(
        after_rollback[&id_a].vault_bytes(),
        after_rollback[&id_a].snapshot_bytes + after_rollback[&id_a].safety_bytes
    );
    assert_eq!(after_rollback[&id_b].safety_count, 0);

    // Purging Alpha resets only Alpha's stats back to zero.
    purge_game_backups(
        &mut cfg,
        &id_a,
        GameTracking::KeepTracked,
        RemoteMode::LocalOnly,
    )
    .unwrap();
    let after_purge = compute_game_storage_stats(&cfg);
    assert_eq!(after_purge[&id_a].snapshot_count, 0);
    assert_eq!(after_purge[&id_a].snapshot_bytes, 0);
    assert_eq!(after_purge[&id_a].snapshot_raw_bytes, 0);
    assert_eq!(after_purge[&id_a].safety_count, 0);
    assert_eq!(after_purge[&id_a].safety_bytes, 0);
    assert_eq!(after_purge[&id_b].snapshot_count, 1);
    assert!(after_purge[&id_b].snapshot_bytes > 0);
}

#[test]
fn snapshot_sizes_track_each_commit_and_isolate_profiles() {
    use save_game_manager::sync_engine::compute_snapshot_sizes;

    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let save_dir = tmp.path().join("saves");
    cfg.games.push(game("Chronicle", save_dir.clone()));
    let id = GameId::new("steam:chronicle");

    let first_bytes = "short save";
    let second_bytes = "much longer save payload for second commit";
    snapshot(
        &mut cfg,
        "steam:chronicle",
        &save_dir.join("slot.sav"),
        first_bytes,
        None,
        RemoteMode::LocalOnly,
    );
    snapshot(
        &mut cfg,
        "steam:chronicle",
        &save_dir.join("slot.sav"),
        second_bytes,
        None,
        RemoteMode::LocalOnly,
    );

    let default_snaps = list_snapshots(&cfg, &id, "", 50).unwrap();
    assert_eq!(default_snaps.len(), 2);
    let default_sizes = compute_snapshot_sizes(&cfg, &id, "", &default_snaps);
    assert_eq!(
        default_sizes.get(&default_snaps[0].commit_hash).copied(),
        Some(second_bytes.len() as u64)
    );
    assert_eq!(
        default_sizes.get(&default_snaps[1].commit_hash).copied(),
        Some(first_bytes.len() as u64)
    );

    // Creating a named profile with its own save size must not leak into default profile sizes.
    create_profile(&mut cfg, &id, "Challenge", "", ProfileStart::Empty).unwrap();
    switch_profile(
        &mut cfg,
        &id,
        "challenge",
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    let prof_bytes = "tiny";
    snapshot(
        &mut cfg,
        "steam:chronicle",
        &save_dir.join("slot.sav"),
        prof_bytes,
        None,
        RemoteMode::LocalOnly,
    );
    let prof_snaps = list_snapshots(&cfg, &id, "challenge", 50).unwrap();
    assert!(!prof_snaps.is_empty());
    let prof_sizes = compute_snapshot_sizes(&cfg, &id, "challenge", &prof_snaps);
    assert_eq!(
        prof_sizes.get(&prof_snaps[0].commit_hash).copied(),
        Some(prof_bytes.len() as u64)
    );
    let rechecked_default = compute_snapshot_sizes(&cfg, &id, "", &default_snaps);
    assert_eq!(rechecked_default, default_sizes);
}

// ---- Backups that must not miss files -------------------------------------------------

fn tracked_paths(repo: &Path) -> String {
    git_in(repo, &["ls-tree", "-r", "--name-only", "HEAD"]).1
}

/// The health of the first game, from a fresh look at its live files.
fn health_of(cfg: &AppConfig) -> GameHealth {
    let live = live_state(cfg, &cfg.games[0]);
    game_health(
        &cfg.games[0],
        HealthInputs {
            process: ProcessState::NotRunning,
            store: StoreState::On,
            live: Some(&live),
        },
    )
}

fn two_machines(
    tmp: &TempDir,
    game_name: &str,
) -> (AppConfig, AppConfig, PathBuf, PathBuf) {
    let remote = bare_remote(tmp.path());
    let mut first = machine(tmp.path(), "first", Some(&remote));
    let mut second = machine(tmp.path(), "second", Some(&remote));
    let first_saves = tmp.path().join("first/saves");
    let second_saves = tmp.path().join("second/saves");
    fs::create_dir_all(&second_saves).unwrap();
    first.games.push(game(game_name, first_saves.clone()));
    second.games.push(game(game_name, second_saves.clone()));
    (first, second, first_saves, second_saves)
}

#[test]
fn a_gitignore_in_a_save_folder_hides_nothing() {
    let tmp = TempDir::new().unwrap();
    let (mut first, mut second, first_saves, second_saves) =
        two_machines(&tmp, "Ignored");
    write(&first_saves.join(".gitignore"), "*.sav\n");
    write(&first_saves.join("hero.sav"), "hero");
    write(&first_saves.join("options.txt"), "options");

    sync(&mut first, "steam:ignored");
    sync(&mut second, "steam:ignored");

    assert!(tracked_paths(&first.local_repo_path).contains("hero.sav"));
    assert_eq!(read(&second_saves.join("hero.sav")), "hero");
}

#[test]
fn a_global_ignore_file_hides_nothing() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("hero.sav"), "hero");
    write(&saves.join("options.txt"), "options");
    cfg.games.push(game("Globally Ignored", saves));
    // The user's global ignore file is `core.excludesFile`; setting it on the repository
    // exercises the same rule without touching this machine's git configuration.
    save_game_manager::git_ops::init_or_open_local_repo(&cfg.local_repo_path, None)
        .unwrap();
    let ignore_file = tmp.path().join("global_ignore");
    write(&ignore_file, "*.sav\n");
    git_in(
        &cfg.local_repo_path,
        &[
            "config",
            "core.excludesFile",
            &ignore_file.display().to_string(),
        ],
    );

    sync(&mut cfg, "steam:globally_ignored");

    assert!(tracked_paths(&cfg.local_repo_path).contains("hero.sav"));
}

#[test]
fn a_gitattributes_in_a_save_folder_leaves_every_byte_alone() {
    let tmp = TempDir::new().unwrap();
    let (mut first, mut second, first_saves, second_saves) = two_machines(&tmp, "Attr");
    write(&first_saves.join(".gitattributes"), "* text=auto eol=lf\n");
    write(&first_saves.join("save.ini"), "a=1\r\nb=2\r\n");

    sync(&mut first, "steam:attr");
    sync(&mut second, "steam:attr");

    assert_eq!(
        fs::read(second_saves.join("save.ini")).unwrap(),
        b"a=1\r\nb=2\r\n"
    );
}

#[test]
fn a_rollback_restores_files_a_gitattributes_marks_export_ignore() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join(".gitattributes"), "hero.sav export-ignore\n");
    write(&saves.join("hero.sav"), "hero");
    write(&saves.join("slot.sav"), "1");
    cfg.games.push(game("Exported", saves.clone()));
    let id = GameId::new("steam:exported");
    sync(&mut cfg, "steam:exported");
    let first = list_snapshots(&cfg, &id, "", 5).unwrap()[0]
        .commit_hash
        .clone();
    write(&saves.join("slot.sav"), "22");
    sync(&mut cfg, "steam:exported");

    rollback_game_to_commit(
        &mut cfg,
        &id,
        &Revision::new(first),
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert_eq!(read(&saves.join("hero.sav")), "hero");
    assert_eq!(read(&saves.join("slot.sav")), "1");
}

#[cfg(unix)]
mod unreadable_saves {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Running as root ignores permissions; these scenarios cannot be set up then.
    fn permissions_are_enforced(locked_folder: &Path) -> bool {
        let enforced = fs::read_dir(locked_folder).is_err();
        if !enforced {
            set_mode(locked_folder, 0o755);
        }
        enforced
    }

    #[test]
    fn an_unreadable_subfolder_is_not_backed_up_as_a_deletion() {
        let tmp = TempDir::new().unwrap();
        let (mut first, mut second, first_saves, second_saves) =
            two_machines(&tmp, "Locked");
        write(&first_saves.join("slot1.sav"), "1");
        write(&first_saves.join("chars/hero.sav"), "hero");
        sync(&mut first, "steam:locked");
        sync(&mut second, "steam:locked");
        assert!(second_saves.join("chars/hero.sav").exists());
        set_mode(&first_saves.join("chars"), 0o000);
        if !permissions_are_enforced(&first_saves.join("chars")) {
            return;
        }
        write(&first_saves.join("slot1.sav"), "1 changed");

        let outcome = sync(&mut first, "steam:locked");
        set_mode(&first_saves.join("chars"), 0o755);
        sync(&mut second, "steam:locked");

        assert_eq!(
            outcome.uploaded,
            vec!["steam:locked"],
            "the readable file is saved"
        );
        assert_eq!(read(&second_saves.join("slot1.sav")), "1 changed");
        assert_eq!(
            read(&second_saves.join("chars/hero.sav")),
            "hero",
            "the other PC must not lose a file only because it could not be read here"
        );
        assert!(
            outcome.warnings.iter().any(|w| w.message.contains("chars")),
            "a warning names the folder: {:?}",
            outcome.warnings
        );
    }

    #[test]
    fn a_game_with_an_unreadable_folder_is_incomplete_not_protected() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = machine(tmp.path(), "solo", None);
        let saves = tmp.path().join("saves");
        write(&saves.join("slot1.sav"), "1");
        write(&saves.join("chars/hero.sav"), "hero");
        cfg.games.push(game("Half Read", saves.clone()));
        sync(&mut cfg, "steam:half_read");
        assert_eq!(health_of(&cfg), GameHealth::Protected);
        set_mode(&saves.join("chars"), 0o000);
        if !permissions_are_enforced(&saves.join("chars")) {
            return;
        }

        sync(&mut cfg, "steam:half_read");
        let health = health_of(&cfg);
        set_mode(&saves.join("chars"), 0o755);

        assert_eq!(health, GameHealth::Incomplete);
        assert_eq!(health.label(), "Incomplete");
        assert_eq!(
            health_of(&cfg),
            GameHealth::ChangesPending,
            "readable again"
        );
    }

    #[test]
    fn a_save_folder_that_cannot_be_listed_is_not_taken_for_an_empty_one() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = machine(tmp.path(), "solo", None);
        let saves = tmp.path().join("saves");
        write(&saves.join("slot1.sav"), "from the last backup");
        cfg.games.push(game("Hidden Folder", saves.clone()));
        sync(&mut cfg, "steam:hidden_folder");
        write(&saves.join("slot1.sav"), "newer progress");
        // Writing is allowed, listing is not: a download would replace the file unseen.
        set_mode(&saves, 0o300);
        if !permissions_are_enforced(&saves) {
            return;
        }

        let outcome = sync(&mut cfg, "steam:hidden_folder");
        set_mode(&saves, 0o755);

        assert!(outcome.downloaded.is_empty(), "{outcome:?}");
        assert!(outcome.skipped.is_empty(), "{:?}", outcome.skipped);
        assert_eq!(read(&saves.join("slot1.sav")), "newer progress");
    }

    #[test]
    fn an_unreadable_folder_in_one_store_does_not_delete_the_files_of_the_other() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = machine(tmp.path(), "solo", None);
        let (steam, gog) = (tmp.path().join("steam"), tmp.path().join("gog"));
        let mut on_steam = game("Linked", steam.clone());
        let mut on_gog = game("Linked", gog.clone());
        on_gog.provider = Provider::Gog;
        on_gog.id = GameId::new("gog:linked");
        for entry in [&mut on_steam, &mut on_gog] {
            entry.sync_across_providers = true;
        }
        cfg.games.push(on_steam);
        cfg.games.push(on_gog);
        write(&gog.join("slot.sav"), "gog");
        write(&gog.join("chars/hero.sav"), "hero");
        let an_hour_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for file in [gog.join("slot.sav"), gog.join("chars/hero.sav")] {
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(an_hour_ago)
                .unwrap();
        }
        write(&steam.join("slot.sav"), "steam, newer");
        write(&steam.join("chars/hero.sav"), "hero");
        set_mode(&steam.join("chars"), 0o000);
        if !permissions_are_enforced(&steam.join("chars")) {
            return;
        }

        sync_games(
            &mut cfg,
            &[GameId::new("steam:linked")],
            SyncOptions::default(),
        )
        .unwrap();
        set_mode(&steam.join("chars"), 0o755);

        assert_eq!(read(&gog.join("chars/hero.sav")), "hero");
    }

    #[test]
    fn a_rollback_changes_nothing_when_a_folder_cannot_be_backed_up_first() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = machine(tmp.path(), "solo", None);
        let saves = tmp.path().join("saves");
        write(&saves.join("slot1.sav"), "1");
        write(&saves.join("chars/hero.sav"), "hero");
        cfg.games.push(game("Backup First", saves.clone()));
        let id = GameId::new("steam:backup_first");
        sync(&mut cfg, "steam:backup_first");
        let first = list_snapshots(&cfg, &id, "", 5).unwrap()[0]
            .commit_hash
            .clone();
        write(&saves.join("slot1.sav"), "22");
        sync(&mut cfg, "steam:backup_first");
        write(&saves.join("slot1.sav"), "333 not yet saved");
        // Searchable but not readable: files in it can be written and deleted, not zipped.
        set_mode(&saves.join("chars"), 0o300);
        if !permissions_are_enforced(&saves.join("chars")) {
            return;
        }

        let result = rollback_game_to_commit(
            &mut cfg,
            &id,
            &Revision::new(first),
            RemoteMode::LocalOnly,
            RunningGames::Known(&BTreeSet::new()),
        );
        set_mode(&saves.join("chars"), 0o755);

        assert!(result.is_err(), "no safety backup could be made");
        assert_eq!(read(&saves.join("slot1.sav")), "333 not yet saved");
        assert_eq!(read(&saves.join("chars/hero.sav")), "hero");
    }
}

#[cfg(unix)]
#[test]
fn a_failing_game_does_not_take_another_games_new_files_with_it() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let (first_saves, last_saves) = (tmp.path().join("aaa"), tmp.path().join("zzz"));
    write(&first_saves.join("slot1.sav"), "1");
    write(&last_saves.join("z.sav"), "z");
    cfg.games.push(game("Aaa", first_saves.clone()));
    cfg.games.push(game("Zzz", last_saves.clone()));
    let ids = [GameId::new("steam:aaa"), GameId::new("steam:zzz")];
    sync_games(&mut cfg, &ids, SyncOptions::default()).unwrap();
    write(&first_saves.join("slot2.sav"), "new slot");
    write(&last_saves.join("z.sav"), "zz");
    fs::set_permissions(last_saves.join("z.sav"), fs::Permissions::from_mode(0o000))
        .unwrap();
    if fs::read(last_saves.join("z.sav")).is_ok() {
        return; // running as root
    }

    let outcome = sync_games(&mut cfg, &ids, SyncOptions::default()).unwrap();
    let again = sync_games(&mut cfg, &ids[..1], SyncOptions::default()).unwrap();

    assert_eq!(outcome.uploaded, vec!["steam:aaa"]);
    assert!(tracked_paths(&cfg.local_repo_path).contains("steam/aaa/slot2.sav"));
    assert_eq!(
        again.unchanged,
        vec!["steam:aaa"],
        "nothing is left to retry"
    );
    assert!(outcome.skipped.iter().any(|(id, _)| id == "steam:zzz"));
}

#[test]
fn a_failed_commit_leaves_the_game_looking_unsaved() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    let mut locked_out = game("Locked Out", saves);
    locked_out.version_tracking = save_game_manager::models::VersionTracking::Manual;
    cfg.games.push(locked_out);
    let build = save_game_manager::models::GameVersion {
        key: save_game_manager::models::VersionKey::new("101"),
        name: "build 101".to_string(),
        source: save_game_manager::models::VersionSource::Manual,
    };
    save_game_manager::git_ops::init_or_open_local_repo(&cfg.local_repo_path, None)
        .unwrap();
    // A git that was killed half-way leaves this behind; it blocks every commit.
    write(&cfg.local_repo_path.join(".git/index.lock"), "");

    let failed = sync_games(
        &mut cfg,
        &[GameId::new("steam:locked_out")],
        SyncOptions {
            label: Some("before the boss"),
            version_override: Some(build.clone()),
            ..Default::default()
        },
    );

    assert!(failed.is_err());
    let game = &cfg.games[0];
    assert!(
        game.last_sync_status
            .as_deref()
            .unwrap_or("")
            .starts_with("Failed"),
        "{:?}",
        game.last_sync_status
    );
    assert_eq!(game.last_synced_at, None);
    assert_eq!(game.sync_state.live_fingerprint, None);
    assert_eq!(game.active_save_label, None);
    assert_eq!(game.version_state.saves_written_by, None);
    assert_ne!(health_of(&cfg), GameHealth::Protected);

    fs::remove_file(cfg.local_repo_path.join(".git/index.lock")).unwrap();
    sync(&mut cfg, "steam:locked_out");
    assert_eq!(health_of(&cfg), GameHealth::Protected);
}

#[test]
fn a_file_git_leaves_out_of_the_snapshot_fails_the_game_instead_of_protecting_it() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    cfg.games.push(game("Skipped", saves.clone()));
    sync(&mut cfg, "steam:skipped");
    // With this flag set, `git add` silently keeps the old content of the file.
    git_in(
        &cfg.local_repo_path,
        &["update-index", "--skip-worktree", "steam/skipped/slot.sav"],
    );
    write(&saves.join("slot.sav"), "2 changed");

    let outcome = sync(&mut cfg, "steam:skipped");

    assert!(outcome.uploaded.is_empty(), "{outcome:?}");
    let (id, why) = outcome.skipped.first().expect("the game is reported");
    assert_eq!(id, "steam:skipped");
    assert!(matches!(why, SkipReason::SaveFailed(_)), "{why}");
    assert_eq!(health_of(&cfg), GameHealth::ChangesPending);
    assert!(
        cfg.games[0]
            .last_sync_status
            .as_deref()
            .unwrap_or("")
            .starts_with("Failed")
    );
}

// ---- Upgrading from a fingerprint without a format version ---------------------------------

/// The fingerprint releases up to 1.0.0-rc.4 recorded: today's recipe without the format line.
fn fingerprint_recorded_by_rc4(cfg: &AppConfig, game: &GameEntry) -> String {
    use save_game_manager::chunker::{normalize_rel_path, to_hex};
    use save_game_manager::sync_engine::collect_root_files;
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(format!(
        "split={};threshold={};chunk={}\n",
        cfg.split_large_saves, cfg.lfs_warning_threshold_mb, cfg.chunk_size_mb
    ));
    for root in game.active_roots() {
        hasher.update(format!(
            "root={}|{}|{:?}|{:?}|{}\n",
            root.id,
            root.path.display(),
            root.include,
            root.exclude,
            root.shared_across_profiles
        ));
        let files =
            collect_root_files(&root, &game.exclude_globs, &cfg.global_exclude_globs)
                .unwrap();
        for rel in files {
            let meta = fs::metadata(root.path.join(&rel)).unwrap();
            let nanos = meta
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            hasher.update(format!(
                "{}\0{}\0{}\n",
                normalize_rel_path(&rel),
                meta.len(),
                nanos
            ));
        }
    }
    to_hex(&hasher.finalize())
}

/// Makes the game look as if rc.4 had been the last to sync it.
fn record_as_rc4_did(cfg: &mut AppConfig) {
    let recorded = fingerprint_recorded_by_rc4(cfg, &cfg.games[0]);
    assert_ne!(
        recorded,
        live_state(cfg, &cfg.games[0]).fingerprint,
        "the format version changes every fingerprint"
    );
    cfg.games[0].sync_state.live_fingerprint = Some(recorded);
}

#[test]
fn the_recheck_after_an_upgrade_leaves_a_game_that_is_in_sync_alone() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    write(&saves.join("options.ini"), "o");
    cfg.games.push(game("Upgraded", saves));
    sync(&mut cfg, "steam:upgraded");
    record_as_rc4_did(&mut cfg);
    assert_eq!(health_of(&cfg), GameHealth::Protected, "no false alarm");

    let first = sync(&mut cfg, "steam:upgraded");
    let second = sync(&mut cfg, "steam:upgraded");

    assert_eq!(first.unchanged, vec!["steam:upgraded"], "{first:?}");
    assert!(first.committed_sha.is_none());
    assert!(first.conflicts.is_empty() && first.downloaded.is_empty());
    assert_eq!(
        cfg.games[0].sync_state.live_fingerprint,
        Some(live_state(&cfg, &cfg.games[0]).fingerprint),
        "recorded in the current format, so the recheck happens once"
    );
    assert_eq!(second.unchanged, vec!["steam:upgraded"]);
}

#[test]
fn the_recheck_after_an_upgrade_saves_a_file_the_old_version_never_stored() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    write(&saves.join("hero.sav"), "hero");
    cfg.games.push(game("Upgraded", saves));
    sync(&mut cfg, "steam:upgraded");
    // What an ignore rule did before: the snapshot lacks hero.sav, yet the game was in sync.
    git_in(
        &cfg.local_repo_path,
        &["rm", "--cached", "-q", "steam/upgraded/hero.sav"],
    );
    git_in(
        &cfg.local_repo_path,
        &["commit", "-q", "-m", "as rc.4 left it"],
    );
    let tree = save_game_manager::git_ops::list_tree(&cfg.local_repo_path, "HEAD")
        .into_iter()
        .collect();
    cfg.games[0].sync_state.mirror_digest = Some(
        save_game_manager::sync_engine::mirror_digest(&tree, &cfg, &cfg.games[0], "").0,
    );
    record_as_rc4_did(&mut cfg);

    let outcome = sync(&mut cfg, "steam:upgraded");

    assert_eq!(outcome.uploaded, vec!["steam:upgraded"], "{outcome:?}");
    assert!(outcome.conflicts.is_empty() && outcome.downloaded.is_empty());
    assert!(tracked_paths(&cfg.local_repo_path).contains("hero.sav"));
}

#[test]
fn a_newer_cloud_snapshot_in_the_pass_of_the_upgrade_is_taken_not_called_a_conflict() {
    let tmp = TempDir::new().unwrap();
    let (mut first, mut second, first_saves, second_saves) =
        two_machines(&tmp, "Upgraded");
    write(&first_saves.join("slot.sav"), "1");
    sync(&mut first, "steam:upgraded");
    sync(&mut second, "steam:upgraded");
    record_as_rc4_did(&mut second);
    write(&first_saves.join("slot.sav"), "2 from the other PC");
    sync(&mut first, "steam:upgraded");

    let outcome = sync(&mut second, "steam:upgraded");

    assert!(outcome.conflicts.is_empty(), "{outcome:?}");
    assert_eq!(outcome.downloaded, vec!["steam:upgraded"], "{outcome:?}");
    assert_eq!(read(&second_saves.join("slot.sav")), "2 from the other PC");
}

#[test]
fn the_upgrade_does_not_hide_a_save_that_really_changed_on_both_sides() {
    let tmp = TempDir::new().unwrap();
    let (mut first, mut second, first_saves, second_saves) =
        two_machines(&tmp, "Upgraded");
    write(&first_saves.join("slot.sav"), "1");
    sync(&mut first, "steam:upgraded");
    sync(&mut second, "steam:upgraded");
    record_as_rc4_did(&mut second);
    write(&first_saves.join("slot.sav"), "2 from the other PC");
    sync(&mut first, "steam:upgraded");
    write(&second_saves.join("slot.sav"), "3 played on this PC");

    let outcome = sync(&mut second, "steam:upgraded");

    assert_eq!(outcome.conflicts, vec!["steam:upgraded"], "{outcome:?}");
    assert_eq!(read(&second_saves.join("slot.sav")), "3 played on this PC");
}

#[test]
fn a_hidden_file_picked_up_by_another_games_snapshot_is_not_downloaded_back() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let (hidden_saves, other_saves) =
        (tmp.path().join("hidden"), tmp.path().join("other"));
    write(&hidden_saves.join(".gitignore"), "*.sav\n");
    write(&hidden_saves.join("hero.sav"), "hero");
    write(&other_saves.join("slot.sav"), "1");
    cfg.games.push(game("Hidden", hidden_saves.clone()));
    cfg.games.push(game("Other", other_saves.clone()));
    let both = [GameId::new("steam:hidden"), GameId::new("steam:other")];
    sync_games(&mut cfg, &both, SyncOptions::default()).unwrap();
    // As rc.4 left it: the ignored file is in the repository folder but not in the snapshot.
    git_in(
        &cfg.local_repo_path,
        &["rm", "--cached", "-q", "steam/hidden/hero.sav"],
    );
    git_in(
        &cfg.local_repo_path,
        &["commit", "-q", "-m", "as rc.4 left it"],
    );
    let tree = save_game_manager::git_ops::list_tree(&cfg.local_repo_path, "HEAD")
        .into_iter()
        .collect();
    cfg.games[0].sync_state.mirror_digest = Some(
        save_game_manager::sync_engine::mirror_digest(&tree, &cfg, &cfg.games[0], "").0,
    );
    let recorded = fingerprint_recorded_by_rc4(&cfg, &cfg.games[0]);
    cfg.games[0].sync_state.live_fingerprint = Some(recorded);
    // A pass for the other game alone commits everything in the repository folder.
    write(&other_saves.join("slot.sav"), "2");
    sync(&mut cfg, "steam:other");
    assert!(tracked_paths(&cfg.local_repo_path).contains("hero.sav"));

    let outcome = sync(&mut cfg, "steam:hidden");

    assert_eq!(outcome.unchanged, vec!["steam:hidden"], "{outcome:?}");
    assert!(outcome.downloaded.is_empty() && outcome.conflicts.is_empty());
    assert!(list_safety_backups(&cfg, &cfg.games[0]).is_empty());
}

#[cfg(unix)]
#[test]
fn a_half_copied_folder_that_cannot_be_removed_stops_the_commit() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let (first_saves, last_saves) = (tmp.path().join("aaa"), tmp.path().join("zzz"));
    write(&first_saves.join("slot1.sav"), "1");
    write(&last_saves.join("a_first.sav"), "copied before the failure");
    write(&last_saves.join("z_locked.sav"), "z");
    cfg.games.push(game("Aaa", first_saves.clone()));
    cfg.games.push(game("Zzz", last_saves.clone()));
    let ids = [GameId::new("steam:aaa"), GameId::new("steam:zzz")];
    sync_games(&mut cfg, &ids, SyncOptions::default()).unwrap();
    write(&first_saves.join("slot1.sav"), "2");
    write(&last_saves.join("a_first.sav"), "changed");
    fs::set_permissions(
        last_saves.join("z_locked.sav"),
        fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    if fs::read(last_saves.join("z_locked.sav")).is_ok() {
        return; // running as root
    }
    // With the index locked, git cannot put the half-copied folder back as it was.
    write(&cfg.local_repo_path.join(".git/index.lock"), "");

    let result = sync_games(&mut cfg, &ids, SyncOptions::default());

    let err = format!("{:#}", result.unwrap_err());
    assert!(err.contains("half-copied folder of Zzz"), "{err}");
    let status = cfg.games[0].last_sync_status.clone().unwrap_or_default();
    assert!(status.starts_with("Failed"), "{status}");
    assert_eq!(
        git_in(&cfg.local_repo_path, &["rev-list", "--count", "HEAD"]).1,
        "1",
        "no snapshot was made"
    );
}

// ---- Replacing live saves safely ---------------------------------------------------------

fn first_snapshot(cfg: &AppConfig, id: &str) -> Revision {
    let newest = &list_snapshots(cfg, &GameId::new(id), "", 5).unwrap()[0];
    Revision::new(newest.commit_hash.clone())
}

#[cfg(target_os = "linux")]
#[test]
fn a_restore_keeps_a_file_whose_name_no_backup_can_hold() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    let odd = saves.join(std::ffi::OsStr::from_bytes(b"caf\xe9.sav"));
    fs::write(&odd, "odd").unwrap();
    cfg.games.push(game("Odd Names", saves.clone()));
    let id = GameId::new("steam:odd_names");
    sync(&mut cfg, "steam:odd_names");
    let first = first_snapshot(&cfg, "steam:odd_names");
    write(&saves.join("slot.sav"), "22");
    sync(&mut cfg, "steam:odd_names");

    rollback_game_to_commit(
        &mut cfg,
        &id,
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert!(odd.exists(), "the odd file was deleted");
    assert_eq!(read(&saves.join("slot.sav")), "1");
}

#[cfg(unix)]
#[test]
fn a_restore_with_an_unreadable_file_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    cfg.games.push(game("Locked File", saves.clone()));
    let id = GameId::new("steam:locked_file");
    sync(&mut cfg, "steam:locked_file");
    let first = first_snapshot(&cfg, "steam:locked_file");
    write(&saves.join("slot.sav"), "22");
    write(&saves.join("locked.sav"), "precious");
    let locked = saves.join("locked.sav");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let enforced = fs::read(&locked).is_err();

    let result = rollback_game_to_commit(
        &mut cfg,
        &id,
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    );
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();

    if !enforced {
        return; // running as root
    }
    assert!(
        result.is_err(),
        "a restore that cannot copy a file first must stop"
    );
    assert_eq!(read(&locked), "precious");
    assert_eq!(read(&saves.join("slot.sav")), "22");
}

#[test]
fn a_restore_leaves_a_gitkeep_alone() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    write(&saves.join("empty_folder/.gitkeep"), "keep");
    cfg.games.push(game("Keeps", saves.clone()));
    let id = GameId::new("steam:keeps");
    sync(&mut cfg, "steam:keeps");
    let first = first_snapshot(&cfg, "steam:keeps");
    write(&saves.join("slot.sav"), "22");
    sync(&mut cfg, "steam:keeps");

    rollback_game_to_commit(
        &mut cfg,
        &id,
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert!(saves.join("empty_folder/.gitkeep").exists());
    assert_eq!(read(&saves.join("slot.sav")), "1");
}

fn linked_stores(tmp: &TempDir) -> (AppConfig, PathBuf, PathBuf) {
    let mut cfg = machine(tmp.path(), "solo", None);
    let steam = tmp.path().join("steam_saves");
    let gog = tmp.path().join("gog_saves");
    let mut on_steam = game("Linked", steam.clone());
    on_steam.sync_across_providers = true;
    let mut on_gog = game("Linked", gog.clone());
    on_gog.id = GameId::new("gog:linked");
    on_gog.provider = Provider::Gog;
    on_gog.sync_across_providers = true;
    cfg.games.push(on_steam);
    cfg.games.push(on_gog);
    (cfg, steam, gog)
}

/// Makes a file look like it was last played an hour ago, so another copy wins.
fn make_older(path: &Path) {
    let an_hour_ago =
        std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(an_hour_ago)
        .unwrap();
}

#[test]
fn a_running_linked_copy_is_not_overwritten() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    write(&gog.join("slot.sav"), "gog progress");
    make_older(&gog.join("slot.sav"));
    write(&steam.join("slot.sav"), "steam");
    let mut options = SyncOptions::default();
    options.running.insert(GameId::new("gog:linked"));

    sync_games(&mut cfg, &[GameId::new("steam:linked")], options).unwrap();

    assert_eq!(read(&gog.join("slot.sav")), "gog progress");
}

#[test]
fn a_linked_copy_is_not_overwritten_when_its_safety_backup_fails() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    write(&gog.join("slot.sav"), "gog progress");
    make_older(&gog.join("slot.sav"));
    write(&steam.join("slot.sav"), "steam");
    // A file where the safety backup folder should be makes every backup fail.
    write(&tmp.path().join("solo/data/safety_backups"), "not a folder");

    sync_games(
        &mut cfg,
        &[GameId::new("steam:linked")],
        SyncOptions::default(),
    )
    .ok();

    assert_eq!(read(&gog.join("slot.sav")), "gog progress");
}

#[test]
fn files_a_game_excludes_are_not_copied_to_its_linked_copy() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    for linked in &mut cfg.games {
        linked.exclude_globs = vec!["video.ini".to_string()];
    }
    write(&gog.join("slot.sav"), "same");
    write(&gog.join("video.ini"), "gog settings");
    make_older(&gog.join("slot.sav"));
    make_older(&gog.join("video.ini"));
    write(&steam.join("slot.sav"), "same");
    write(&steam.join("video.ini"), "steam settings");

    sync_games(
        &mut cfg,
        &[GameId::new("steam:linked")],
        SyncOptions::default(),
    )
    .unwrap();

    assert_eq!(read(&gog.join("video.ini")), "gog settings");
}

#[cfg(unix)]
#[test]
fn one_failing_linked_copy_does_not_stop_the_other_games() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    write(&steam.join("slot.sav"), "steam");
    let other_saves = tmp.path().join("other_saves");
    write(&other_saves.join("o.sav"), "o");
    cfg.games.push(game("Other", other_saves));
    fs::create_dir_all(&gog).unwrap();
    fs::set_permissions(&gog, fs::Permissions::from_mode(0o555)).unwrap();
    let enforced = fs::write(gog.join("probe"), "x").is_err();

    let result = sync_games(
        &mut cfg,
        &[GameId::new("steam:linked"), GameId::new("steam:other")],
        SyncOptions::default(),
    );
    fs::set_permissions(&gog, fs::Permissions::from_mode(0o755)).unwrap();

    if !enforced {
        return; // running as root
    }
    let outcome = result.expect("a failing copy is a skip, not a failed pass");
    assert!(outcome.uploaded.contains(&GameId::new("steam:other")));
    let skipped: Vec<_> = outcome.skipped.iter().map(|(id, _)| id.as_str()).collect();
    assert!(skipped.contains(&"gog:linked"), "{skipped:?}");
}

#[test]
fn a_linked_copy_on_an_unplugged_drive_gets_no_folder() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, _gog) = linked_stores(&tmp);
    cfg.games[1].save_dir = tmp.path().join("mnt/usb/deep/er/saves");
    cfg.games[1].install_dir = Some(tmp.path().join("mnt/usb/game"));
    write(&steam.join("slot.sav"), "steam");

    sync_games(
        &mut cfg,
        &[GameId::new("steam:linked")],
        SyncOptions::default(),
    )
    .unwrap();

    assert!(
        !tmp.path().join("mnt").exists(),
        "a folder was made on the unplugged drive"
    );
}

/// What a safety backup zip holds under `entry`, e.g. `saves/slot.sav`.
fn zip_entry(zip: &Path, entry: &str) -> String {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    let mut text = String::new();
    archive
        .by_name(entry)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn restore_all_keeps_a_safety_copy_of_newer_saves() {
    use save_game_manager::portability::reinstate_full_structure;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Restore All");
    cfg.provider_libraries.clear();
    write(&saves.join("slot.sav"), "old");
    sync(&mut cfg, "steam:restore_all");
    write(&saves.join("slot.sav"), "newer unsaved progress");

    reinstate_full_structure(
        &mut cfg,
        None,
        &tmp.path().join("fallback"),
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    let backups = list_safety_backups(&cfg, &cfg.games[0]);
    assert_eq!(backups.len(), 1, "one safety backup of the newer saves");
    assert_eq!(
        zip_entry(&backups[0].path, "saves/slot.sav"),
        "newer unsaved progress"
    );
}

#[test]
fn restore_all_puts_a_cloud_only_game_in_the_fallback_folder() {
    use save_game_manager::portability::reinstate_full_structure;
    let tmp = TempDir::new().unwrap();
    let (mut first, mut second, first_saves, _) = two_machines(&tmp, "Cloud Only");
    first.provider_libraries.clear();
    second.provider_libraries.clear();
    write(&first_saves.join("slot.sav"), "s");
    sync(&mut first, "steam:cloud_only");
    second.games.clear();
    pull_cloud_catalog(&mut second).unwrap();
    assert!(second.games[0].is_placeholder());
    let fallback = tmp.path().join("fallback");

    reinstate_full_structure(
        &mut second,
        None,
        &fallback,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    let located = &second.games[0];
    assert_eq!(located.save_dir, fallback.join("steam").join("cloud_only"));
    assert!(!located.is_placeholder());
    assert!(located.enabled, "a located game is protected");
    assert_eq!(read(&located.save_dir.join("slot.sav")), "s");
}

#[test]
fn undoing_to_the_oldest_safety_backup_restores_from_it() {
    use save_game_manager::safety::{create_safety_backup, undo_from_safety_backup};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Undo Oldest");
    cfg.safety_backup_keep = 2;
    write(&saves.join("slot.sav"), "one");
    let game = cfg.games[0].clone();
    let oldest = create_safety_backup(&cfg, &game, "one").unwrap().unwrap();
    write(&saves.join("slot.sav"), "two");
    create_safety_backup(&cfg, &game, "two").unwrap();
    write(&saves.join("slot.sav"), "three");

    let put_back = undo_from_safety_backup(
        &cfg,
        &game,
        &oldest,
        RunningGames::Known(&BTreeSet::new()),
    );

    assert_eq!(put_back.unwrap(), 1);
    assert_eq!(read(&saves.join("slot.sav")), "one");
    let kept: Vec<String> = list_safety_backups(&cfg, &game)
        .iter()
        .map(|backup| backup.reason.clone())
        .collect();
    assert_eq!(
        kept,
        ["before undo", "two"],
        "the present was backed up before it"
    );
    let present = &list_safety_backups(&cfg, &game)[0].path;
    assert_eq!(zip_entry(present, "saves/slot.sav"), "three");
}

#[test]
fn a_safety_backup_of_more_than_twenty_thousand_files_can_be_put_back() {
    use save_game_manager::safety::{create_safety_backup, undo_from_safety_backup};
    let tmp = TempDir::new().unwrap();
    let (cfg, _other, saves, _) = two_machines(&tmp, "Many Files");
    fs::create_dir_all(&saves).unwrap();
    for number in 0..20_050 {
        fs::write(saves.join(format!("f{number}")), "x").unwrap();
    }
    let game = cfg.games[0].clone();
    let zip = create_safety_backup(&cfg, &game, "big").unwrap().unwrap();
    fs::remove_dir_all(&saves).unwrap();
    fs::create_dir_all(&saves).unwrap();

    let put_back = undo_from_safety_backup(
        &cfg,
        &game,
        &zip,
        RunningGames::Known(&BTreeSet::new()),
    );

    assert_eq!(put_back.unwrap(), 20_050);
    assert_eq!(fs::read_dir(&saves).unwrap().count(), 20_050);
}

#[test]
fn a_zip_that_only_claims_to_be_a_safety_backup_stays_bounded() {
    use save_game_manager::safety::ArchiveTrust;
    let tmp = TempDir::new().unwrap();
    let (cfg, _other, saves, _) = two_machines(&tmp, "Claims");
    write(&saves.join("slot.sav"), "1");
    let game = cfg.games[0].clone();
    let own = save_game_manager::safety::create_safety_backup(&cfg, &game, "mine")
        .unwrap()
        .unwrap();
    let copied_elsewhere = tmp.path().join("downloaded.zip");
    fs::copy(&own, &copied_elsewhere).unwrap();

    assert_eq!(ArchiveTrust::of(&cfg, &own), ArchiveTrust::OwnBackup);
    assert!(
        read_backup_info(&copied_elsewhere).is_some(),
        "it says it is ours"
    );
    assert_eq!(
        ArchiveTrust::of(&cfg, &copied_elsewhere),
        ArchiveTrust::Untrusted
    );
}

#[test]
fn safety_backups_are_named_in_utc_and_never_collide() {
    use save_game_manager::safety::create_safety_backup;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Names");
    cfg.safety_backup_keep = 20;
    write(&saves.join("slot.sav"), "1");
    let game = cfg.games[0].clone();

    let made: Vec<PathBuf> = (0..5)
        .map(|_| create_safety_backup(&cfg, &game, "again").unwrap().unwrap())
        .collect();

    let mut distinct = made.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 5, "five backups, five files: {made:?}");
    let name = made[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.contains("Z_") || name.contains("Z-"),
        "UTC marker in {name}"
    );
    let listed: Vec<PathBuf> = list_safety_backups(&cfg, &game)
        .into_iter()
        .map(|backup| backup.path)
        .collect();
    let mut newest_first = made.clone();
    newest_first.reverse();
    assert_eq!(listed, newest_first);
}

#[test]
fn safety_backups_made_before_the_names_were_utc_are_still_listed_in_order() {
    use save_game_manager::safety::create_safety_backup;
    let tmp = TempDir::new().unwrap();
    let (cfg, _other, saves, _) = two_machines(&tmp, "Old Names");
    write(&saves.join("slot.sav"), "1");
    let game = cfg.games[0].clone();
    let new = create_safety_backup(&cfg, &game, "new").unwrap().unwrap();
    let folder = new.parent().unwrap().to_path_buf();
    // Two backups from the time when stamps were local time, one long ago and one in 2999.
    fs::copy(&new, folder.join("20200101-120000000_long-ago.zip")).unwrap();
    fs::copy(&new, folder.join("29991231-120000000_far-future.zip")).unwrap();

    let listed: Vec<String> = list_safety_backups(&cfg, &game)
        .into_iter()
        .map(|backup| backup.reason)
        .collect();

    assert_eq!(listed, ["far future", "new", "long ago"]);
}

// ---- Switching profiles safely ---------------------------------------------------------

/// A game with the saves of a main profile that has unsaved progress, and a second profile.
fn game_with_two_profiles(tmp: &TempDir) -> (AppConfig, PathBuf) {
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("a.sav"), "main a");
    write(&saves.join("z.sav"), "main z");
    cfg.games.push(game("Two Profiles", saves.clone()));
    let id = GameId::new("steam:two_profiles");
    sync(&mut cfg, "steam:two_profiles");
    create_profile(&mut cfg, &id, "Alt", "", ProfileStart::CopyOfCurrent).unwrap();
    (cfg, saves)
}

#[cfg(unix)]
#[test]
fn a_profile_switch_stops_when_the_outgoing_saves_could_not_be_saved() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, saves) = game_with_two_profiles(&tmp);
    let id = GameId::new("steam:two_profiles");
    write(&saves.join("a.sav"), "main a, played since");
    let alt = cfg.games[0].profiles[0].id.clone();
    // The repository copy cannot be written: the progress cannot be saved before the switch.
    let stored = cfg.local_repo_path.join("steam/two_profiles");
    fs::set_permissions(stored.join("a.sav"), fs::Permissions::from_mode(0o444))
        .unwrap();
    fs::set_permissions(&stored, fs::Permissions::from_mode(0o555)).unwrap();
    let enforced = fs::write(stored.join("probe"), "x").is_err();

    let switched = switch_profile(
        &mut cfg,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    );
    fs::set_permissions(&stored, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(stored.join("a.sav"), fs::Permissions::from_mode(0o644))
        .unwrap();

    if !enforced {
        return; // running as root
    }
    assert!(switched.is_err(), "the switch went ahead: {switched:?}");
    assert_eq!(cfg.games[0].active_profile, "");
    assert_eq!(read(&saves.join("a.sav")), "main a, played since");
}

#[test]
fn a_profile_switch_that_fails_halfway_puts_the_files_back() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, saves) = game_with_two_profiles(&tmp);
    let id = GameId::new("steam:two_profiles");
    let alt = cfg.games[0].profiles[0].id.clone();
    // The other profile holds a changed file, then a split file whose parts are gone.
    let alt_folder = cfg
        .local_repo_path
        .join("steam/two_profiles")
        .join(PROFILES_DIR)
        .join(&alt);
    write(&alt_folder.join("a.sav"), "alt a");
    write(
        &alt_folder.join("z.sav.sgm_manifest.json"),
        r#"{"original_file_name":"z.sav","total_size":3,"full_sha256":"00","chunk_size":3,"chunks":[{"part_file_name":"z.sav.sgm_part.000","index":0,"size":3,"sha256":"00"}]}"#,
    );
    fs::remove_file(alt_folder.join("z.sav")).unwrap();

    let switched = switch_profile(
        &mut cfg,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    );

    let message = format!("{:#}", switched.unwrap_err());
    assert!(message.contains("put back as it was"), "{message}");
    assert_eq!(read(&saves.join("a.sav")), "main a");
    assert_eq!(read(&saves.join("z.sav")), "main z");
    assert_eq!(cfg.games[0].active_profile, "");
}

#[test]
fn restore_all_skips_a_running_game_and_says_so() {
    use save_game_manager::portability::reinstate_full_structure;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Busy");
    cfg.provider_libraries.clear();
    write(&saves.join("slot.sav"), "old");
    sync(&mut cfg, "steam:busy");
    write(&saves.join("slot.sav"), "being played right now");
    let running: BTreeSet<GameId> = [GameId::new("steam:busy")].into();

    let outcome = reinstate_full_structure(
        &mut cfg,
        None,
        &tmp.path().join("fallback"),
        RunningGames::Known(&running),
    )
    .unwrap();

    assert_eq!(outcome.games_reinstated, 0);
    assert_eq!(
        outcome.skipped,
        vec![(GameId::new("steam:busy"), SkipReason::GameRunning)]
    );
    assert_eq!(read(&saves.join("slot.sav")), "being played right now");
    assert!(list_safety_backups(&cfg, &cfg.games[0]).is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn restore_all_does_not_write_into_a_folder_that_is_only_a_guess() {
    use save_game_manager::portability::reinstate_full_structure;
    let tmp = TempDir::new().unwrap();
    let (mut first, mut second, first_saves, _) = two_machines(&tmp, "Guessed");
    first.provider_libraries.clear();
    write(&first_saves.join("slot.sav"), "s");
    sync(&mut first, "steam:guessed");
    second.games.clear();
    pull_cloud_catalog(&mut second).unwrap();
    // Installed here, with some other program's folder in its Proton prefix: the launcher
    // lists that as the game's save folder, but nothing says it is.
    let steam = tmp.path().join("steam_second");
    second.provider_libraries = fake_steam(&steam, &[("999", "Guessed", "Guessed")]);
    let studio = steam
        .join("steamapps/compatdata/999/pfx/drive_c/users/steamuser/AppData/Roaming/SomeStudio");
    write(&studio.join("other.dat"), "somebody else's");
    let fallback = tmp.path().join("fallback");

    reinstate_full_structure(
        &mut second,
        None,
        &fallback,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert_eq!(second.games[0].save_dir, fallback.join("steam/guessed"));
    assert!(!studio.join("slot.sav").exists(), "restored into the guess");
}

#[test]
fn a_failing_linked_copy_counts_as_a_failure_for_on_error() {
    use save_game_manager::sync_engine::OnError;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    write(&gog.join("slot.sav"), "gog progress");
    make_older(&gog.join("slot.sav"));
    write(&steam.join("slot.sav"), "steam");
    write(&tmp.path().join("solo/data/safety_backups"), "not a folder");
    let other_saves = tmp.path().join("other_saves");
    write(&other_saves.join("o.sav"), "o");
    cfg.games.push(game("Other", other_saves));

    let outcome = sync_games(
        &mut cfg,
        &[GameId::new("steam:linked"), GameId::new("steam:other")],
        SyncOptions {
            on_error: OnError::Abort,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(
        outcome
            .skipped
            .iter()
            .any(|(id, reason)| id == "gog:linked" && reason.needs_attention()),
        "{:?}",
        outcome.skipped
    );
    assert!(
        outcome.uploaded.is_empty(),
        "nothing was attempted after it"
    );
    assert!(outcome.not_attempted.contains(&GameId::new("steam:other")));
}

#[test]
fn a_linked_copy_waiting_for_a_decision_neither_gives_nor_receives() {
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    write(&gog.join("slot.sav"), "gog progress");
    make_older(&gog.join("slot.sav"));
    write(&steam.join("slot.sav"), "steam");
    cfg.games[1].sync_state.conflict = Some(save_game_manager::models::ConflictInfo {
        detected_at: chrono::Utc::now(),
        cloud_commit: "abc".into(),
        cloud_machine: None,
        cloud_time: None,
    });

    sync_games(
        &mut cfg,
        &[GameId::new("steam:linked")],
        SyncOptions::default(),
    )
    .unwrap();

    assert_eq!(read(&gog.join("slot.sav")), "gog progress");
}

#[test]
fn a_game_whose_restore_was_interrupted_waits_until_a_snapshot_is_restored() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "1");
    cfg.games.push(game("Half Done", saves.clone()));
    let id = GameId::new("steam:half_done");
    sync(&mut cfg, "steam:half_done");
    let first = first_snapshot(&cfg, "steam:half_done");
    cfg.games[0].sync_state.interrupted_restore =
        Some(save_game_manager::models::InterruptedRestore {
            noticed_at: chrono::Utc::now(),
            message: "The restore of Half Done was interrupted.".to_string(),
        });
    write(&saves.join("slot.sav"), "a mix of old and new");

    let waiting =
        sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default())
            .unwrap();

    assert!(matches!(
        waiting.skipped.as_slice(),
        [(_, SkipReason::RestoreInterrupted(_))]
    ));
    assert_eq!(health_of(&cfg), GameHealth::RestoreInterrupted);

    rollback_game_to_commit(
        &mut cfg,
        &id,
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert!(cfg.games[0].sync_state.interrupted_restore.is_none());
    assert_ne!(health_of(&cfg), GameHealth::RestoreInterrupted);
}

#[test]
fn an_online_save_is_not_laid_over_a_game_that_is_running() {
    use save_game_manager::models::Provider as P;
    use save_game_manager::portability::{OnlineSaveImportRequest, import_online_save};
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("saves");
    write(&saves.join("slot.sav"), "mine");
    let download = tmp.path().join("download/slot.sav");
    write(&download, "from the internet");
    let running: BTreeSet<GameId> = [GameId::new("steam:imported")].into();
    let request = OnlineSaveImportRequest {
        source_path: download,
        game_name: "Imported".into(),
        provider: P::Steam,
        target_save_dir: saves.clone(),
        label: None,
        backup_existing_before_import: false,
    };

    let result = import_online_save(
        &mut cfg,
        &request,
        RemoteMode::LocalOnly,
        RunningGames::Known(&running),
    );

    assert!(result.is_err());
    assert_eq!(read(&saves.join("slot.sav")), "mine");
}

// ---- Putting saves in place: what a review found --------------------------------------------

/// What every safety backup of the first game holds for files named `file_name`.
fn zipped_copies(cfg: &AppConfig, file_name: &str) -> Vec<String> {
    use std::io::Read;
    let mut copies = Vec::new();
    for backup in list_safety_backups(cfg, &cfg.games[0]) {
        let mut archive =
            zip::ZipArchive::new(fs::File::open(&backup.path).unwrap()).unwrap();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            if entry.name().unwrap().ends_with(file_name) {
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                copies.push(text);
            }
        }
    }
    copies
}

/// The content of `path` in the newest snapshot.
fn newest_stored(cfg: &AppConfig, path: &str) -> String {
    git_in(&cfg.local_repo_path, &["show", &format!("HEAD:{path}")]).1
}

#[test]
fn an_import_that_overwrites_an_excluded_file_keeps_a_copy_of_it() {
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteReason, RootContent,
    };
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Excluded");
    cfg.games[0].exclude_globs = vec!["settings.ini".into()];
    write(&saves.join("slot.sav"), "1");
    write(&saves.join("settings.ini"), "mine");
    write(&saves.join("Logs/run.txt"), "mine");
    let incoming = tmp.path().join("incoming");
    write(&incoming.join("settings.ini"), "theirs");
    write(&incoming.join("Logs/run.txt"), "theirs");
    let game = cfg.games[0].clone();
    let contents = [RootContent::from_loose_files(
        &game.primary_root(),
        &incoming,
        Leftovers::Keep,
    )
    .unwrap()];

    LiveOverwrite::of(&game)
        .because(OverwriteReason::Import)
        .while_running(RunningGames::CheckedByCaller)
        .put_in_place(&cfg, &contents)
        .unwrap();

    assert_eq!(read(&saves.join("settings.ini")), "theirs");
    assert_eq!(zipped_copies(&cfg, "settings.ini"), ["mine"]);
    assert_eq!(zipped_copies(&cfg, "run.txt"), ["mine"]);
}

#[test]
fn an_overwrite_of_a_folder_with_only_excluded_files_still_zips_them() {
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteReason, RootContent,
    };
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Only Excluded");
    cfg.games[0].exclude_globs = vec!["settings.ini".into()];
    write(&saves.join("settings.ini"), "mine");
    let incoming = tmp.path().join("incoming");
    write(&incoming.join("settings.ini"), "theirs");
    let game = cfg.games[0].clone();
    let contents = [RootContent::from_loose_files(
        &game.primary_root(),
        &incoming,
        Leftovers::Keep,
    )
    .unwrap()];

    LiveOverwrite::of(&game)
        .because(OverwriteReason::Import)
        .while_running(RunningGames::CheckedByCaller)
        .put_in_place(&cfg, &contents)
        .unwrap();

    assert_eq!(zipped_copies(&cfg, "settings.ini"), ["mine"]);
}

#[cfg(unix)]
#[test]
fn a_failed_import_does_not_delete_an_excluded_file() {
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteReason, RootContent,
    };
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Failing Import");
    cfg.games[0].exclude_globs = vec!["a_settings.ini".into()];
    write(&saves.join("slot.sav"), "1");
    write(&saves.join("a_settings.ini"), "mine");
    write(&saves.join("ro/x.sav"), "x");
    let incoming = tmp.path().join("incoming");
    write(&incoming.join("a_settings.ini"), "theirs");
    write(&incoming.join("ro/x.sav"), "new");
    fs::set_permissions(saves.join("ro"), fs::Permissions::from_mode(0o555)).unwrap();
    let enforced = fs::write(saves.join("ro/probe"), "x").is_err();
    let game = cfg.games[0].clone();
    let contents = [RootContent::from_loose_files(
        &game.primary_root(),
        &incoming,
        Leftovers::Keep,
    )
    .unwrap()];

    let result = LiveOverwrite::of(&game)
        .because(OverwriteReason::Import)
        .while_running(RunningGames::CheckedByCaller)
        .put_in_place(&cfg, &contents);
    fs::set_permissions(saves.join("ro"), fs::Permissions::from_mode(0o755)).unwrap();

    if !enforced {
        return; // running as root
    }
    assert!(result.is_err());
    assert_eq!(read(&saves.join("a_settings.ini")), "mine");
}

#[test]
fn recovery_waits_for_a_drive_that_is_unplugged() {
    use save_game_manager::instance::JobLock;
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteReason, RootContent, recover_interrupted,
    };
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("mnt/usb/g/saves");
    cfg.games.push(game("Usb Game", saves.clone()));
    write(&saves.join("s1.sav"), "old1");
    write(&saves.join("s2.sav"), "old2");
    let incoming = tmp.path().join("incoming");
    write(&incoming.join("s1.sav"), "new1");
    write(&incoming.join("s2.sav"), "new2");
    let game = cfg.games[0].clone();
    let contents = [RootContent::from_loose_files(
        &game.primary_root(),
        &incoming,
        Leftovers::Keep,
    )
    .unwrap()];
    let mut overwrite = LiveOverwrite::of(&game)
        .because(OverwriteReason::Restore)
        .while_running(RunningGames::CheckedByCaller)
        .prepare(&cfg)
        .unwrap();
    overwrite.replace_with(&cfg, &contents).unwrap();
    std::mem::forget(overwrite); // SaveVault was killed before it could finish
    fs::write(saves.join("s2.sav"), "old2").unwrap(); // the second file had not been written yet
    fs::rename(tmp.path().join("mnt/usb"), tmp.path().join("away")).unwrap();
    let lock = JobLock::try_acquire_at(&tmp.path().join("job.lock")).unwrap();

    let while_away =
        recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));

    assert!(
        !tmp.path().join("mnt/usb").exists(),
        "no folder is made on the missing drive"
    );
    assert!(
        while_away
            .notices
            .iter()
            .all(|n| n.message.contains("drive")),
        "{:?}",
        while_away.notices
    );
    fs::rename(tmp.path().join("away"), tmp.path().join("mnt/usb")).unwrap();
    recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));
    assert_eq!(read(&saves.join("s1.sav")), "old1");
    assert_eq!(read(&saves.join("s2.sav")), "old2");
}

#[test]
fn a_profile_switch_whose_config_was_never_saved_does_not_mix_profiles() {
    use save_game_manager::instance::JobLock;
    use save_game_manager::overwrite::recover_interrupted;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Mixed");
    let id = GameId::new("steam:mixed");
    let nobody = BTreeSet::new();
    write(&saves.join("s.sav"), "main");
    sync(&mut cfg, "steam:mixed");
    let alt = create_profile(&mut cfg, &id, "Alt", "", ProfileStart::Empty).unwrap();
    switch_profile(
        &mut cfg,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&nobody),
    )
    .unwrap();
    write(&saves.join("s.sav"), "alt");
    switch_profile(
        &mut cfg,
        &id,
        "",
        RemoteMode::LocalOnly,
        RunningGames::Known(&nobody),
    )
    .unwrap();
    assert_eq!(read(&saves.join("s.sav")), "main");
    // Switch once more, but the process stops before its config is saved.
    let mut never_saved = cfg.clone();
    switch_profile(
        &mut never_saved,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&nobody),
    )
    .unwrap();
    drop(never_saved);
    let lock = JobLock::try_acquire_at(&tmp.path().join("job.lock")).unwrap();

    recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));
    sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default()).unwrap();

    assert_eq!(read(&saves.join("s.sav")), "main");
    assert_eq!(newest_stored(&cfg, "steam/mixed/s.sav"), "main");
}

/// A switch whose settings were never saved, after which the player went on playing.
fn switched_without_saving_then_played_on(
    tmp: &TempDir,
) -> (AppConfig, PathBuf, GameId, String) {
    let (mut cfg, _other, saves, _) = two_machines(tmp, "Played On");
    let id = GameId::new("steam:played_on");
    let nobody = BTreeSet::new();
    write(&saves.join("s.sav"), "main");
    sync(&mut cfg, "steam:played_on");
    let alt = create_profile(&mut cfg, &id, "Alt", "", ProfileStart::Empty).unwrap();
    let mut never_saved = cfg.clone();
    switch_profile(
        &mut never_saved,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&nobody),
    )
    .unwrap();
    drop(never_saved);
    write(&saves.join("s.sav"), "alt, played on");
    (cfg, saves, id, alt)
}

#[test]
fn playing_on_after_an_unsaved_profile_switch_completes_the_switch() {
    use save_game_manager::overwrite::{RecoveryOutcome, recover_interrupted};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, saves, id, alt) = switched_without_saving_then_played_on(&tmp);
    let lock = job_lock(&tmp);

    let report =
        recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));
    report.discard_settled_notes();
    sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default()).unwrap();

    assert_eq!(report.notices.len(), 1, "{:?}", report.notices);
    assert_eq!(report.notices[0].outcome, RecoveryOutcome::SwitchCompleted);
    assert!(
        report.notices[0].message.contains("Alt"),
        "{:?}",
        report.notices
    );
    assert!(report.config_changed);
    assert_eq!(cfg.games[0].active_profile, alt);
    assert_eq!(read(&saves.join("s.sav")), "alt, played on");
    assert_eq!(newest_stored(&cfg, "steam/played_on/s.sav"), "main");
    let in_alt = format!("steam/played_on/@sgm_profiles/{alt}/s.sav");
    assert_eq!(newest_stored(&cfg, &in_alt), "alt, played on");
}

#[test]
fn an_unsaved_profile_switch_to_a_deleted_profile_uploads_nothing() {
    use save_game_manager::overwrite::{RecoveryOutcome, recover_interrupted};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, saves, id, alt) = switched_without_saving_then_played_on(&tmp);
    cfg.games[0].profiles.retain(|profile| profile.id != alt);
    let lock = job_lock(&tmp);

    let report =
        recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));
    let synced =
        sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default())
            .unwrap();

    assert_eq!(report.notices[0].outcome, RecoveryOutcome::NeedsAttention);
    assert!(cfg.games[0].sync_state.interrupted_restore.is_some());
    assert!(synced.uploaded.is_empty(), "{:?}", synced.uploaded);
    assert_eq!(read(&saves.join("s.sav")), "alt, played on");
    assert_eq!(newest_stored(&cfg, "steam/played_on/s.sav"), "main");
}

#[test]
fn a_half_restored_game_is_not_uploaded_by_a_profile_switch() {
    use save_game_manager::models::InterruptedRestore;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Half");
    let id = GameId::new("steam:half");
    write(&saves.join("s.sav"), "good");
    sync(&mut cfg, "steam:half");
    let alt = create_profile(&mut cfg, &id, "Alt", "", ProfileStart::Empty).unwrap();
    write(&saves.join("s.sav"), "half");
    cfg.games[0].sync_state.interrupted_restore = Some(InterruptedRestore {
        noticed_at: chrono::Utc::now(),
        message: "The restore of Half was interrupted.".into(),
    });

    let switched = switch_profile(
        &mut cfg,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    );

    assert!(format!("{:#}", switched.unwrap_err()).contains("was interrupted"));
    assert_eq!(newest_stored(&cfg, "steam/half/s.sav"), "good");
    assert_eq!(cfg.games[0].active_profile, "");
}

// ---- An overwrite that never finished: waiting, blocking, settling ----------------------------

/// Puts `files` over the first game's save folder and then stops, as a killed SaveVault would:
/// the note stays behind.
fn leave_an_overwrite_unfinished(cfg: &AppConfig, files: &[(&str, &str)]) {
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteReason, RootContent, StoredFile,
        StoredSource,
    };
    let game = cfg.games[0].clone();
    let contents = [RootContent {
        root: game.primary_root(),
        files: files
            .iter()
            .map(|(name, text)| StoredFile {
                rel: PathBuf::from(name),
                source: StoredSource::Bytes(text.as_bytes().to_vec()),
            })
            .collect(),
        leftovers: Leftovers::Keep,
    }];
    let mut overwrite = LiveOverwrite::of(&game)
        .because(OverwriteReason::Restore)
        .while_running(RunningGames::CheckedByCaller)
        .prepare(cfg)
        .unwrap();
    overwrite.replace_with(cfg, &contents).unwrap();
    std::mem::forget(overwrite);
}

fn job_lock(tmp: &TempDir) -> save_game_manager::instance::JobLock {
    save_game_manager::instance::JobLock::try_acquire_at(&tmp.path().join("job.lock"))
        .unwrap()
}

#[test]
fn recovery_waits_while_the_game_is_open_and_says_so_once() {
    use save_game_manager::overwrite::{RecoveryOutcome, recover_interrupted};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Open Game");
    write(&saves.join("slot.sav"), "mine");
    leave_an_overwrite_unfinished(&cfg, &[("slot.sav", "half restored")]);
    let running: BTreeSet<GameId> = [GameId::new("steam:open_game")].into();
    let lock = job_lock(&tmp);

    let first = recover_interrupted(&mut cfg, &lock, RunningGames::Known(&running));
    let second = recover_interrupted(&mut cfg, &lock, RunningGames::Known(&running));
    let after_closing =
        recover_interrupted(&mut cfg, &lock, RunningGames::Known(&BTreeSet::new()));

    assert_eq!(first.notices.len(), 1, "{first:?}");
    assert_eq!(first.notices[0].outcome, RecoveryOutcome::Waiting);
    assert!(first.notices[0].message.contains("running"));
    assert!(second.notices.is_empty(), "said again: {second:?}");
    assert_eq!(after_closing.notices[0].outcome, RecoveryOutcome::PutBack);
    after_closing.discard_settled_notes();
    assert_eq!(read(&saves.join("slot.sav")), "mine");
    assert_eq!(
        save_game_manager::overwrite::pending_journals(&cfg).len(),
        0
    );
}

#[test]
fn a_drive_that_is_away_is_waited_for_and_said_once_while_sync_leaves_the_game_alone() {
    use save_game_manager::overwrite::recover_interrupted;
    let tmp = TempDir::new().unwrap();
    let mut cfg = machine(tmp.path(), "solo", None);
    let saves = tmp.path().join("mnt/usb/g/saves");
    cfg.games.push(game("Away Game", saves.clone()));
    write(&saves.join("s.sav"), "mine");
    leave_an_overwrite_unfinished(&cfg, &[("s.sav", "half restored")]);
    fs::rename(tmp.path().join("mnt/usb"), tmp.path().join("away")).unwrap();
    let lock = job_lock(&tmp);

    let first = recover_interrupted(&mut cfg, &lock, RunningGames::CheckedByCaller);
    let second = recover_interrupted(&mut cfg, &lock, RunningGames::CheckedByCaller);
    let synced = sync_games(
        &mut cfg,
        &[GameId::new("steam:away_game")],
        SyncOptions::default(),
    )
    .unwrap();

    assert_eq!(first.notices.len(), 1);
    assert!(second.notices.is_empty(), "said again: {second:?}");
    assert!(
        matches!(
            synced.skipped.as_slice(),
            [(_, SkipReason::RestoreInterrupted(_))]
                | [(_, SkipReason::LocationUnavailable)]
        ),
        "{:?}",
        synced.skipped
    );
    assert!(first.config_changed, "the status says what it waits for");
}

#[test]
fn while_a_restore_is_unsettled_nothing_else_is_put_on_the_game_and_its_zip_is_kept() {
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteError, OverwriteReason, OverwriteRefused,
        RootContent, recover_interrupted,
    };
    use save_game_manager::safety::create_safety_backup;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Unsettled");
    cfg.safety_backup_keep = 1;
    write(&saves.join("slot.sav"), "v1");
    sync(&mut cfg, "steam:unsettled");
    let first = first_snapshot(&cfg, "steam:unsettled");
    write(&saves.join("slot.sav"), "v2, played since");
    leave_an_overwrite_unfinished(&cfg, &[("slot.sav", "half restored")]);
    let pending_zip = list_safety_backups(&cfg, &cfg.games[0])[0].path.clone();
    let id = GameId::new("steam:unsettled");
    let running: BTreeSet<GameId> = [id.clone()].into();
    let lock = job_lock(&tmp);
    recover_interrupted(&mut cfg, &lock, RunningGames::Known(&running));
    let game = cfg.games[0].clone();

    let synced =
        sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default())
            .unwrap();
    let import = LiveOverwrite::of(&game)
        .because(OverwriteReason::Import)
        .while_running(RunningGames::CheckedByCaller)
        .put_in_place(
            &cfg,
            &[RootContent::empty(&game.primary_root(), Leftovers::Keep)],
        );
    for _ in 0..3 {
        create_safety_backup(&cfg, &game, "more").unwrap();
    }

    assert!(matches!(
        synced.skipped.as_slice(),
        [(_, SkipReason::RestoreInterrupted(_))]
    ));
    assert!(matches!(
        import,
        Err(OverwriteError::Refused(
            OverwriteRefused::RestoreInterrupted { .. }
        ))
    ));
    assert!(
        pending_zip.is_file(),
        "a zip a note points to is not pruned"
    );
    // The player's own choice of a snapshot settles it.
    rollback_game_to_commit(
        &mut cfg,
        &id,
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(read(&saves.join("slot.sav")), "v1");
    assert!(save_game_manager::overwrite::pending_journals(&cfg).is_empty());
}

#[test]
fn the_note_outlives_recovery_until_the_settings_that_carry_the_mark_are_saved() {
    use save_game_manager::overwrite::recover_interrupted;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "No Zip");
    cfg.safety_backups = false;
    write(&saves.join("slot.sav"), "mine");
    leave_an_overwrite_unfinished(&cfg, &[("slot.sav", "half restored")]);
    let lock = job_lock(&tmp);

    let report = recover_interrupted(&mut cfg, &lock, RunningGames::CheckedByCaller);

    assert!(report.config_changed);
    assert!(cfg.games[0].sync_state.interrupted_restore.is_some());
    assert_eq!(
        save_game_manager::overwrite::pending_journals(&cfg).len(),
        1,
        "still there: the settings are not saved yet"
    );
    report.discard_settled_notes();
    assert!(save_game_manager::overwrite::pending_journals(&cfg).is_empty());
}

#[test]
fn a_sync_that_merely_keeps_local_saves_does_not_lift_the_mark_but_an_explicit_choice_does()
 {
    use save_game_manager::models::InterruptedRestore;
    use save_game_manager::sync_engine::{ConflictOverride, InterruptedRestorePolicy};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Marked");
    let id = GameId::new("steam:marked");
    write(&saves.join("s.sav"), "good");
    sync(&mut cfg, "steam:marked");
    write(&saves.join("s.sav"), "half");
    cfg.games[0].sync_state.interrupted_restore = Some(InterruptedRestore {
        noticed_at: chrono::Utc::now(),
        message: "The restore of Marked was interrupted.".into(),
    });
    let keep_local = SyncOptions {
        on_conflict: ConflictOverride::KeepLocal,
        ..Default::default()
    };

    let kept = sync_games(&mut cfg, std::slice::from_ref(&id), keep_local).unwrap();
    assert!(matches!(
        kept.skipped.as_slice(),
        [(_, SkipReason::RestoreInterrupted(_))]
    ));
    assert_eq!(newest_stored(&cfg, "steam/marked/s.sav"), "good");
    assert!(cfg.games[0].sync_state.interrupted_restore.is_some());

    let chosen = SyncOptions {
        on_conflict: ConflictOverride::KeepLocal,
        interrupted_restore: InterruptedRestorePolicy::TakeFilesAsTheyAre,
        ..Default::default()
    };
    sync_games(&mut cfg, std::slice::from_ref(&id), chosen).unwrap();
    assert_eq!(newest_stored(&cfg, "steam/marked/s.sav"), "half");
    assert!(cfg.games[0].sync_state.interrupted_restore.is_none());
}

#[test]
fn a_half_restored_game_cannot_start_a_trial_or_be_copied_into_a_profile() {
    use save_game_manager::models::InterruptedRestore;
    use save_game_manager::trial::{TrialOptions, start_trial};
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Half Trial");
    let id = GameId::new("steam:half_trial");
    write(&saves.join("s.sav"), "good");
    sync(&mut cfg, "steam:half_trial");
    let first = first_snapshot(&cfg, "steam:half_trial");
    write(&saves.join("s.sav"), "half");
    cfg.games[0].sync_state.interrupted_restore = Some(InterruptedRestore {
        noticed_at: chrono::Utc::now(),
        message: "The restore of Half Trial was interrupted.".into(),
    });

    let trial = start_trial(
        &mut cfg,
        &id,
        &first,
        TrialOptions {
            revert: save_game_manager::models::TrialRevert::Manual,
            track_changes: false,
            source_label: "v1".into(),
        },
    );
    let copy = create_profile(&mut cfg, &id, "Copy", "", ProfileStart::CopyOfCurrent);

    assert!(format!("{:#}", trial.unwrap_err()).contains("was interrupted"));
    assert!(format!("{:#}", copy.unwrap_err()).contains("was interrupted"));
    assert_eq!(newest_stored(&cfg, "steam/half_trial/s.sav"), "good");
    assert_eq!(read(&saves.join("s.sav")), "half");
}

#[test]
fn a_profile_switch_that_was_saved_is_left_alone_by_the_next_job() {
    use save_game_manager::overwrite::recover_interrupted;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Saved Switch");
    let id = GameId::new("steam:saved_switch");
    write(&saves.join("s.sav"), "main");
    sync(&mut cfg, "steam:saved_switch");
    let alt = create_profile(&mut cfg, &id, "Alt", "", ProfileStart::Empty).unwrap();
    switch_profile(
        &mut cfg,
        &id,
        &alt,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();
    assert_eq!(cfg.games[0].active_profile, alt);
    assert!(!saves.join("s.sav").exists());

    let lock = job_lock(&tmp);
    let report = recover_interrupted(&mut cfg, &lock, RunningGames::CheckedByCaller);
    report.discard_settled_notes();

    assert!(report.notices.is_empty(), "{report:?}");
    assert!(!saves.join("s.sav").exists(), "the switch stays");
    assert!(save_game_manager::overwrite::pending_journals(&cfg).is_empty());
}

#[test]
fn a_linked_copy_that_takes_no_part_in_a_restore_is_not_said_to_have_been_rolled_back()
{
    let tmp = TempDir::new().unwrap();
    let (mut cfg, steam, gog) = linked_stores(&tmp);
    write(&steam.join("slot.sav"), "v1");
    write(&gog.join("slot.sav"), "v1");
    cfg.games[1].primary_root_enabled = false;
    sync_games(
        &mut cfg,
        &[GameId::new("steam:linked")],
        SyncOptions::default(),
    )
    .unwrap();
    let first = first_snapshot(&cfg, "steam:linked");
    write(&steam.join("slot.sav"), "v2");
    write(&gog.join("slot.sav"), "gog's own");
    sync_games(
        &mut cfg,
        &[GameId::new("steam:linked")],
        SyncOptions::default(),
    )
    .unwrap();

    rollback_game_to_commit(
        &mut cfg,
        &GameId::new("steam:linked"),
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    )
    .unwrap();

    assert_eq!(read(&steam.join("slot.sav")), "v1");
    assert_eq!(read(&gog.join("slot.sav")), "gog's own");
    let status = cfg.games[1].last_sync_status.clone().unwrap_or_default();
    assert!(!status.contains("Rolled back"), "{status}");
}

#[cfg(unix)]
#[test]
fn a_rollback_that_could_not_be_recorded_keeps_the_status_that_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let (mut cfg, _other, saves, _) = two_machines(&tmp, "Unrecorded");
    let id = GameId::new("steam:unrecorded");
    write(&saves.join("slot.sav"), "v1");
    sync(&mut cfg, "steam:unrecorded");
    let first = first_snapshot(&cfg, "steam:unrecorded");
    write(&saves.join("slot.sav"), "v2");
    sync(&mut cfg, "steam:unrecorded");
    // The repository's working copy cannot be written, so the restored state cannot be saved.
    let stored = cfg.local_repo_path.join("steam/unrecorded");
    fs::set_permissions(stored.join("slot.sav"), fs::Permissions::from_mode(0o444))
        .unwrap();
    fs::set_permissions(&stored, fs::Permissions::from_mode(0o555)).unwrap();
    let enforced = fs::write(stored.join("probe"), "x").is_err();

    let rolled = rollback_game_to_commit(
        &mut cfg,
        &id,
        &first,
        RemoteMode::LocalOnly,
        RunningGames::Known(&BTreeSet::new()),
    );
    fs::set_permissions(&stored, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(stored.join("slot.sav"), fs::Permissions::from_mode(0o644))
        .unwrap();

    if !enforced {
        return; // running as root
    }
    assert!(
        rolled.is_ok(),
        "the files themselves were restored: {rolled:?}"
    );
    assert_eq!(read(&saves.join("slot.sav")), "v1");
    let status = cfg.games[0].last_sync_status.clone().unwrap_or_default();
    assert!(status.starts_with("Failed"), "{status}");
}

// ---- Stopping a pass on request (Ctrl-C) -----------------------------------------------

#[test]
fn a_stop_request_ends_the_pass_between_games_and_keeps_what_was_done() {
    use std::cell::Cell;
    let tmp = TempDir::new().unwrap();
    let remote = bare_remote(tmp.path());
    let mut cfg = machine(tmp.path(), "solo", Some(&remote));
    let ids = ["steam:first", "steam:second", "steam:third"].map(GameId::new);
    for (name, id) in ["First", "Second", "Third"].iter().zip(&ids) {
        let saves = tmp
            .path()
            .join(format!("saves_{}", id.as_str().replace(':', "_")));
        write(&saves.join("slot.sav"), name);
        cfg.games.push(game(name, saves));
    }
    // Asked before every game: the second question is Ctrl-C.
    let asked = Cell::new(0);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() >= 2
    };

    let outcome = sync_games(
        &mut cfg,
        &ids,
        SyncOptions {
            remote: RemoteMode::PushAndPull,
            stop_requested: Some(&stop),
            ..Default::default()
        },
    )
    .unwrap();

    assert!(outcome.interrupted);
    assert_eq!(outcome.uploaded, [ids[0].clone()]);
    assert_eq!(outcome.not_attempted, [ids[1].clone(), ids[2].clone()]);
    let stored = git_in(
        &cfg.local_repo_path,
        &["ls-tree", "-r", "--name-only", "HEAD"],
    )
    .1;
    assert!(
        stored.contains("steam/first/slot.sav"),
        "what was done is committed"
    );
    assert!(!stored.contains("steam/second"), "{stored}");
    assert!(!stored.contains("steam/third"), "{stored}");
    assert!(cfg.games[0].sync_state.live_fingerprint.is_some());
    assert!(cfg.games[1].sync_state.live_fingerprint.is_none());
    assert!(
        !outcome.pushed_to_remote,
        "an interrupted pass uploads nothing"
    );
    let uploaded = git_in(&remote, &["rev-parse", "--verify", "-q", "HEAD"]).0;
    assert!(!uploaded, "nothing reached the cloud");
}
