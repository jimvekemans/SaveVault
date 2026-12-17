//! Two PCs that share one repository: what an edited label, a deleted profile, a rewritten
//! history or a game removed on one PC means on the other, and what a pass that was stopped
//! halfway leaves behind.
//!
//! A "PC" here is its own configuration, its own data folder and its own saves; the only thing
//! the PCs have in common is the bare repository in the cloud folder.

use save_game_manager::config::default_config;
use save_game_manager::git_ops::Revision;
use save_game_manager::models::{
    AppConfig, AuthMethod, GameEntry, GameId, GameVersion, Provider, RemoteMode,
    RemoteUrl, Secret, VersionCheckpoint, VersionKey, VersionSource,
};
use save_game_manager::portability::prepare_external_repo;
use save_game_manager::profiles::{
    ProfileStart, create_profile, delete_profile, rename_profile,
};
use save_game_manager::sync_engine::{
    SnapshotFolder, SyncOptions, SyncOutcome, delete_snapshot, remove_game_entry,
    set_save_state_label, sync_games,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use tempfile::TempDir;

/// Keeps git and SaveVault away from the real home, settings and git configuration of whoever
/// runs the tests. Set once, before the first test starts a process.
fn isolate_environment() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = TempDir::new().unwrap();
        let root = home.path();
        let global = root.join("gitconfig");
        fs::write(&global, "").unwrap();
        #[allow(unsafe_code)]
        // SAFETY: the standard library guards the environment of the processes it starts,
        // and nothing else in this test binary reads it while the first test sets it up.
        unsafe {
            std::env::set_var("HOME", root);
            std::env::set_var("XDG_CONFIG_HOME", root.join("xdg_config"));
            std::env::set_var("XDG_DATA_HOME", root.join("xdg_data"));
            std::env::set_var("XDG_CACHE_HOME", root.join("xdg_cache"));
            std::env::set_var("XDG_RUNTIME_DIR", root.join("xdg_runtime"));
            std::env::set_var("SAVEVAULT_DATA_DIR", root.join("savevault_data"));
            std::env::set_var("GIT_CONFIG_GLOBAL", &global);
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        }
        home
    });
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn bare_cloud(root: &Path) -> PathBuf {
    isolate_environment();
    let path = root.join("cloud.git");
    let out = Command::new("git")
        .args(["init", "--bare", "-q", "-b", "main"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(out.status.success());
    path
}

/// One PC: its settings, its saves folder and the name of its data folder.
struct Pc {
    config: AppConfig,
    saves: PathBuf,
}

impl Pc {
    fn new(root: &Path, name: &str, cloud: &Path) -> Pc {
        let mut config = default_config();
        config.local_repo_path = root.join(name).join("data").join("repo");
        config.machine_name = name.to_string();
        config.auth = AuthMethod::PersonalAccessToken {
            token: Secret::default(),
            github_username: String::new(),
        };
        config.custom_remote_url = Some(RemoteUrl::new(cloud.display().to_string()));
        config.sync_enabled = true;
        Pc {
            config,
            saves: root.join(name).join("saves"),
        }
    }

    /// Tracks `name` with its saves in `<saves>/<slug>`.
    fn track(&mut self, name: &str) -> GameId {
        let slug = name.to_lowercase().replace(' ', "_");
        let id = GameId::new(format!("steam:{slug}"));
        let save_dir = self.saves.join(&slug);
        fs::create_dir_all(&save_dir).unwrap();
        self.config.games.push(GameEntry {
            id: id.clone(),
            name: name.to_string(),
            game_slug: slug,
            provider: Provider::Steam,
            save_dir,
            enabled: true,
            ..Default::default()
        });
        id
    }

    fn game(&self, id: &GameId) -> &GameEntry {
        self.config.games.iter().find(|g| g.id == *id).unwrap()
    }

    fn live(&self, id: &GameId, file: &str) -> PathBuf {
        self.game(id).save_dir.join(file)
    }

    fn write(&self, id: &GameId, file: &str, content: &str) {
        let path = self.live(id, file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn sync(&mut self, id: &GameId) -> SyncOutcome {
        sync_games(
            &mut self.config,
            std::slice::from_ref(id),
            SyncOptions {
                remote: RemoteMode::PushAndPull,
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// A pass that only saves on this PC: nothing is fetched or uploaded.
    fn sync_here_only(&mut self, id: &GameId) -> SyncOutcome {
        sync_games(
            &mut self.config,
            std::slice::from_ref(id),
            SyncOptions {
                remote: RemoteMode::LocalOnly,
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn repo(&self) -> &Path {
        &self.config.local_repo_path
    }

    /// The file of the newest snapshot, as git holds it.
    fn stored(&self, path: &str) -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.repo())
            .args(["cat-file", "blob", &format!("HEAD:{path}")])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn head(&self) -> String {
        git_in(self.repo(), &["rev-parse", "HEAD"])
    }
}

fn newest_snapshot(pc: &Pc, id: &GameId) -> Revision {
    let list =
        save_game_manager::sync_engine::list_snapshots(&pc.config, id, "", 1).unwrap();
    Revision::new(list[0].commit_hash.clone())
}

#[test]
fn a_file_name_with_brackets_is_not_a_pattern_when_the_cloud_deletes_it() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let slots = a.track("Slots");
    let other = a.track("Other");
    b.track("Slots");
    b.track("Other");
    a.write(&slots, "save[1].dat", "bracketed");
    a.write(&slots, "save1.dat", "plain");
    a.write(&other, "x.sav", "1");
    a.sync(&slots);
    a.sync(&other);
    b.sync(&slots);
    b.sync(&other);
    fs::remove_file(a.live(&slots, "save[1].dat")).unwrap();
    a.sync(&slots);

    // This PC saved another game before it heard from the cloud, so the cloud's deletion
    // is merged into a history of its own, not fast-forwarded to.
    b.write(&other, "x.sav", "22");
    b.sync_here_only(&other);
    b.sync(&other);

    assert_eq!(
        b.stored("steam/slots/save[1].dat"),
        None,
        "the cloud deleted it"
    );
    assert_eq!(
        b.stored("steam/slots/save1.dat").as_deref(),
        Some("plain"),
        "save1.dat was not what the cloud deleted"
    );
}

fn label_of(pc: &Pc, id: &GameId, commit: &Revision) -> Option<String> {
    pc.config
        .save_state_labels
        .iter()
        .find(|l| l.game_id == *id && l.commit_hash == commit.as_str())
        .map(|l| l.label.clone())
}

fn profile_names(pc: &Pc, id: &GameId) -> Vec<String> {
    pc.game(id)
        .profiles
        .iter()
        .map(|p| p.name.clone())
        .collect()
}

#[test]
fn an_edited_label_reaches_the_other_pc_and_sticks() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Boss Rush");
    b.track("Boss Rush");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let snapshot = newest_snapshot(&a, &game);
    set_save_state_label(&mut a.config, &game, &snapshot, "before boss").unwrap();
    a.write(&game, "slot.sav", "22");
    a.sync(&game);
    b.sync(&game);
    assert_eq!(
        label_of(&b, &game, &snapshot).as_deref(),
        Some("before boss")
    );

    set_save_state_label(&mut a.config, &game, &snapshot, "after boss").unwrap();
    a.write(&game, "slot.sav", "333");
    a.sync(&game);
    b.sync(&game);

    assert_eq!(
        label_of(&b, &game, &snapshot).as_deref(),
        Some("after boss")
    );
    a.sync(&game);
    assert_eq!(
        label_of(&a, &game, &snapshot).as_deref(),
        Some("after boss"),
        "and the other PC's copy does not bring the old text back"
    );
}

#[test]
fn a_label_edited_on_the_other_pc_later_wins_here() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Boss Rush");
    b.track("Boss Rush");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let snapshot = newest_snapshot(&a, &game);
    set_save_state_label(&mut a.config, &game, &snapshot, "first").unwrap();
    a.write(&game, "slot.sav", "22");
    a.sync(&game);
    b.sync(&game);

    set_save_state_label(&mut b.config, &game, &snapshot, "second").unwrap();
    b.write(&game, "slot.sav", "333");
    b.sync(&game);
    a.sync(&game);

    assert_eq!(label_of(&a, &game, &snapshot).as_deref(), Some("second"));
    assert_eq!(label_of(&b, &game, &snapshot).as_deref(), Some("second"));
}

/// How many commits the cloud holds on its branch.
fn commits_in_cloud(cloud: &Path) -> usize {
    git_in(cloud, &["rev-list", "--count", "main"])
        .parse()
        .unwrap()
}

#[test]
fn two_pcs_that_do_nothing_for_three_passes_add_no_commits() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Boss Rush");
    b.track("Boss Rush");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let snapshot = newest_snapshot(&a, &game);
    // The label shown beside the game is this PC's own: the other one never set it.
    set_save_state_label(&mut a.config, &game, &snapshot, "before boss").unwrap();
    assert_eq!(
        a.game(&game).active_save_label.as_deref(),
        Some("before boss")
    );
    for _ in 0..2 {
        a.sync(&game);
        b.sync(&game);
    }
    let settled = commits_in_cloud(&cloud);
    let (a_head, b_head) = (a.head(), b.head());

    for _ in 0..3 {
        a.sync(&game);
        b.sync(&game);
    }

    assert_eq!(
        commits_in_cloud(&cloud),
        settled,
        "{}",
        git_in(&cloud, &["log", "--oneline", "-8", "main"])
    );
    assert_eq!((a.head(), b.head()), (a_head, b_head));
}

#[test]
fn a_label_that_cannot_be_committed_is_not_kept() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let game = a.track("Boss Rush");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let snapshot = newest_snapshot(&a, &game);
    // Another program's git is working in the repository: committing is refused.
    fs::write(a.repo().join(".git").join("index.lock"), "").unwrap();

    let refused = set_save_state_label(&mut a.config, &game, &snapshot, "before boss");

    assert!(refused.is_err());
    assert_eq!(label_of(&a, &game, &snapshot), None);
    assert_eq!(a.game(&game).active_save_label, None);
}

/// Two PCs with the game and one extra profile, both up to date.
fn two_pcs_with_a_profile(tmp: &Path) -> (Pc, Pc, GameId, String) {
    let cloud = bare_cloud(tmp);
    let mut a = Pc::new(tmp, "a", &cloud);
    let mut b = Pc::new(tmp, "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let alt =
        create_profile(&mut a.config, &game, "Alt", "", ProfileStart::CopyOfCurrent)
            .unwrap();
    a.sync(&game);
    b.sync(&game);
    (a, b, game, alt)
}

#[test]
fn a_renamed_profile_reaches_the_other_pc_and_the_newest_name_wins() {
    let tmp = TempDir::new().unwrap();
    let (mut a, mut b, game, alt) = two_pcs_with_a_profile(tmp.path());
    assert_eq!(profile_names(&b, &game), vec!["Alt"]);

    rename_profile(&mut a.config, &game, &alt, "Hard mode").unwrap();
    a.sync(&game);
    b.sync(&game);
    assert_eq!(
        profile_names(&b, &game),
        vec!["Hard mode"],
        "a's name arrived"
    );

    rename_profile(&mut b.config, &game, &alt, "Nightmare").unwrap();
    b.sync(&game);
    a.sync(&game);
    b.sync(&game);

    assert_eq!(
        profile_names(&a, &game),
        vec!["Nightmare"],
        "b's later name won"
    );
    assert_eq!(profile_names(&b, &game), vec!["Nightmare"]);
}

#[test]
fn two_renames_before_either_pc_syncs_end_with_the_later_one_on_both() {
    let tmp = TempDir::new().unwrap();
    let (mut a, mut b, game, alt) = two_pcs_with_a_profile(tmp.path());

    rename_profile(&mut a.config, &game, &alt, "First").unwrap();
    rename_profile(&mut b.config, &game, &alt, "Second").unwrap();
    a.sync(&game);
    b.sync(&game);
    a.sync(&game);
    b.sync(&game);

    assert_eq!(profile_names(&a, &game), vec!["Second"]);
    assert_eq!(profile_names(&b, &game), vec!["Second"]);
}

#[test]
fn the_name_of_the_main_profile_follows_to_the_other_pc_too() {
    let tmp = TempDir::new().unwrap();
    let (mut a, mut b, game, _alt) = two_pcs_with_a_profile(tmp.path());

    rename_profile(&mut a.config, &game, "", "Story run").unwrap();
    a.sync(&game);
    b.sync(&game);
    rename_profile(&mut b.config, &game, "", "Speed run").unwrap();
    b.sync(&game);
    a.sync(&game);

    assert_eq!(a.game(&game).profile_name(""), "Speed run");
    assert_eq!(b.game(&game).profile_name(""), "Speed run");
}

#[test]
fn a_profile_that_cannot_be_renamed_keeps_its_name() {
    let tmp = TempDir::new().unwrap();
    let (mut a, _b, game, alt) = two_pcs_with_a_profile(tmp.path());
    // Another program's git is working in the repository: committing is refused.
    fs::write(a.repo().join(".git").join("index.lock"), "").unwrap();

    let refused = rename_profile(&mut a.config, &game, &alt, "Hard mode");

    assert!(refused.is_err());
    assert_eq!(profile_names(&a, &game), vec!["Alt"]);
}

#[test]
fn a_deleted_profile_is_gone_on_the_other_pc_and_stays_gone() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let alt =
        create_profile(&mut a.config, &game, "Alt", "", ProfileStart::CopyOfCurrent)
            .unwrap();
    a.sync(&game);
    b.sync(&game);
    assert_eq!(
        profile_names(&b, &game),
        vec!["Alt"],
        "it reached the other PC"
    );

    delete_profile(&mut a.config, &game, &alt).unwrap();
    a.write(&game, "slot.sav", "4444");
    a.sync(&game);
    b.write(&game, "other.sav", "x");
    b.sync(&game);
    a.sync(&game);
    b.sync(&game);

    assert!(profile_names(&b, &game).is_empty(), "b still lists it");
    assert!(profile_names(&a, &game).is_empty(), "it came back on a");
}

#[test]
fn a_profile_made_again_after_it_was_deleted_is_a_new_profile_and_stays() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let alt =
        create_profile(&mut a.config, &game, "Alt", "", ProfileStart::Empty).unwrap();
    a.sync(&game);
    b.sync(&game);
    delete_profile(&mut a.config, &game, &alt).unwrap();
    a.sync(&game);
    b.sync(&game);
    assert!(profile_names(&b, &game).is_empty());

    create_profile(&mut b.config, &game, "Alt", "again", ProfileStart::Empty).unwrap();
    b.sync(&game);
    a.sync(&game);
    b.sync(&game);

    assert_eq!(profile_names(&a, &game), vec!["Alt"]);
    assert_eq!(profile_names(&b, &game), vec!["Alt"]);
}

fn tracked_ids(pc: &Pc) -> Vec<String> {
    pc.config.games.iter().map(|g| g.id.to_string()).collect()
}

#[test]
fn a_game_removed_with_its_backups_does_not_come_back_from_the_other_pc() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let doomed = a.track("Doomed");
    let kept = a.track("Kept");
    b.track("Doomed");
    b.track("Kept");
    a.write(&doomed, "slot.sav", "1");
    a.write(&kept, "slot.sav", "1");
    a.sync(&doomed);
    a.sync(&kept);
    b.sync(&doomed);
    b.sync(&kept);

    remove_game_entry(
        &mut a.config,
        &doomed,
        SnapshotFolder::Delete,
        RemoteMode::PushAndPull,
    )
    .unwrap();
    b.sync(&doomed); // the cloud folder is gone: this PC pauses the game
    b.write(&kept, "slot.sav", "22");
    b.sync(&kept); // and its next catalog goes up
    a.sync(&kept);

    assert_eq!(
        tracked_ids(&a),
        vec!["steam:kept"],
        "the removed game came back on a"
    );
    assert!(!b.game(&doomed).enabled, "b stopped tracking it");
    b.sync(&kept);
    assert_eq!(tracked_ids(&a), vec!["steam:kept"]);
}

#[test]
fn a_game_removed_with_its_backups_kept_is_offered_again_as_a_cloud_game() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let kept = a.track("Kept");
    a.write(&kept, "slot.sav", "1");
    a.sync(&kept);

    remove_game_entry(
        &mut a.config,
        &kept,
        SnapshotFolder::Keep,
        RemoteMode::PushAndPull,
    )
    .unwrap();
    let other = a.track("Other");
    a.write(&other, "slot.sav", "1");
    a.sync(&other);

    let offered = a.config.games.iter().find(|g| g.id == kept).unwrap();
    assert!(!offered.enabled, "it is listed, not tracked");
    assert!(
        offered.is_placeholder(),
        "its backups are still in the repository"
    );
}

#[test]
fn the_label_of_a_snapshot_deleted_on_the_other_pc_goes_with_it() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Boss Rush");
    b.track("Boss Rush");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    a.write(&game, "slot.sav", "22");
    a.sync(&game);
    let middle = newest_snapshot(&a, &game);
    set_save_state_label(&mut a.config, &game, &middle, "doomed").unwrap();
    a.write(&game, "slot.sav", "333");
    a.sync(&game);
    b.sync(&game);
    assert_eq!(label_of(&b, &game, &middle).as_deref(), Some("doomed"));

    delete_snapshot(&mut a.config, &game, "", &middle, RemoteMode::PushAndPull)
        .unwrap();
    b.sync(&game);

    assert_eq!(
        label_of(&b, &game, &middle),
        None,
        "b keeps a label of nothing"
    );
    let stale = b
        .config
        .save_state_labels
        .iter()
        .any(|l| l.label == "doomed");
    assert!(!stale, "{:?}", b.config.save_state_labels);
}

fn pin(game: &GameId, snapshot: &Revision) -> VersionCheckpoint {
    VersionCheckpoint {
        game_id: game.clone(),
        profile_id: String::new(),
        version: GameVersion {
            key: VersionKey::new("1.0"),
            name: "1.0".into(),
            source: VersionSource::Manual,
        },
        commit_hash: snapshot.to_string(),
        pinned_at: chrono::Utc::now(),
        machine: None,
    }
}

#[test]
fn the_version_pin_of_a_snapshot_deleted_on_the_other_pc_goes_with_it() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Boss Rush");
    b.track("Boss Rush");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    a.write(&game, "slot.sav", "22");
    a.sync(&game);
    let middle = newest_snapshot(&a, &game);
    a.config.version_checkpoints.push(pin(&game, &middle));
    a.write(&game, "slot.sav", "333");
    a.sync(&game);
    b.sync(&game);
    assert_eq!(b.config.version_checkpoints.len(), 1, "the pin reached b");

    delete_snapshot(&mut a.config, &game, "", &middle, RemoteMode::PushAndPull)
        .unwrap();
    b.sync(&game);

    assert!(
        b.config.version_checkpoints.is_empty(),
        "{:?}",
        b.config.version_checkpoints
    );
}

fn cloud_catalog(cloud: &Path) -> serde_json::Value {
    serde_json::from_str(&git_in(cloud, &["show", "main:sgm_repo_metadata.json"]))
        .unwrap()
}

/// What an older SaveVault does on its turn: it clones the cloud, writes the catalog it
/// remembers (version 2, no list of deletions) and uploads it.
fn an_older_version_uploads_this_catalog(
    root: &Path,
    cloud: &Path,
    mut catalog: serde_json::Value,
) {
    catalog["version"] = serde_json::json!(2);
    catalog.as_object_mut().unwrap().remove("removed");
    let older = root.join("older_pc");
    let out = Command::new("git")
        .args(["clone", "-q"])
        .arg(cloud)
        .arg(&older)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::write(
        older.join("sgm_repo_metadata.json"),
        serde_json::to_string_pretty(&catalog).unwrap(),
    )
    .unwrap();
    git_in(&older, &["add", "-A"]);
    git_in(
        &older,
        &[
            "-c",
            "user.name=older",
            "-c",
            "user.email=older@example.com",
            "commit",
            "-q",
            "-m",
            "Sync Slots\n\nMachine: older",
        ],
    );
    git_in(&older, &["push", "-q", "origin", "main"]);
}

#[test]
fn a_deleted_profile_stays_deleted_when_an_older_version_rewrites_the_catalog() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    let alt =
        create_profile(&mut a.config, &game, "Alt", "", ProfileStart::Empty).unwrap();
    a.sync(&game);
    b.sync(&game);
    let before_deletion = cloud_catalog(&cloud);
    delete_profile(&mut a.config, &game, &alt).unwrap();
    a.sync(&game);
    b.sync(&game);
    assert!(
        cloud_catalog(&cloud)["removed"].is_array(),
        "the deletion is listed"
    );

    an_older_version_uploads_this_catalog(tmp.path(), &cloud, before_deletion);
    let mut c = Pc::new(tmp.path(), "c", &cloud);
    c.track("Slots");
    c.sync(&game);
    assert_eq!(
        profile_names(&c, &game),
        vec!["Alt"],
        "a PC that never heard of the deletion"
    );

    a.sync(&game);
    b.sync(&game);
    c.sync(&game);

    for (name, pc) in [("a", &a), ("b", &b), ("c", &c)] {
        assert!(profile_names(pc, &game).is_empty(), "{name} lists it again");
    }
    let listed = cloud_catalog(&cloud)["removed"].as_array().unwrap().len();
    assert_eq!(listed, 1, "the PC that deleted it wrote the deletion back");
    assert_eq!(cloud_catalog(&cloud)["version"], 3);
}

fn snapshots(pc: &Pc, id: &GameId) -> Vec<save_game_manager::models::CommitInfo> {
    save_game_manager::sync_engine::list_snapshots(&pc.config, id, "", 100).unwrap()
}

fn by_machine(pc: &Pc, id: &GameId, machine: &str) -> usize {
    snapshots(pc, id)
        .iter()
        .filter(|c| c.machine.as_deref() == Some(machine))
        .count()
}

fn commit_exists(pc: &Pc, commit: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(pc.repo())
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .output()
        .unwrap()
        .status
        .success()
}

fn marker_at(repo: &Path, rev: &str) -> Option<serde_json::Value> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "blob", &format!("{rev}:sgm_history.json")])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).unwrap())
}

/// Every commit the branch pointed at, newest first.
fn branch_positions(repo: &Path) -> Vec<String> {
    git_in(repo, &["reflog", "show", "--format=%H", "refs/heads/main"])
        .lines()
        .map(str::to_string)
        .collect()
}

fn history(repo: &Path) -> Vec<String> {
    git_in(repo, &["rev-list", "main"])
        .lines()
        .map(str::to_string)
        .collect()
}

/// The branch must never stand on a rewritten history that lacks the marker saying so: the
/// marker is part of the commit the branch moves to.
fn assert_branch_never_shows_history_without_its_marker(pc: &Pc, before: &[String]) {
    for position in branch_positions(pc.repo()) {
        if before.contains(&position) {
            continue;
        }
        let marker = marker_at(pc.repo(), &position);
        assert!(
            marker.is_some_and(|m| m["generation"].as_u64().unwrap_or(0) >= 1),
            "the branch stood on {position}, rewritten history without its marker"
        );
    }
}

fn three_snapshots(pc: &mut Pc, id: &GameId) {
    for content in ["1", "22", "333"] {
        pc.write(id, "slot.sav", content);
        pc.sync(id);
    }
}

#[test]
fn compacting_moves_the_branch_once_straight_to_history_that_carries_its_marker() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let game = a.track("Slots");
    three_snapshots(&mut a, &game);
    let before = history(a.repo());

    let summary = save_game_manager::sync_engine::compact_snapshot_history_before(
        &mut a.config,
        chrono::Utc::now() + chrono::Duration::hours(1),
        RemoteMode::LocalOnly,
    )
    .unwrap();

    assert!(summary.is_some_and(|s| s.removed_snapshots > 0));
    assert_branch_never_shows_history_without_its_marker(&a, &before);
    let marker = marker_at(a.repo(), "HEAD").unwrap();
    assert_eq!(marker["generation"], 1);
    assert!(
        marker["rewrite_id"]
            .as_str()
            .is_some_and(|id| id.len() >= 8)
    );
}

#[test]
fn deleting_a_snapshot_moves_the_branch_once_straight_to_history_that_carries_its_marker()
 {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let game = a.track("Slots");
    three_snapshots(&mut a, &game);
    let middle = Revision::new(snapshots(&a, &game)[1].commit_hash.clone());
    let before = history(a.repo());

    delete_snapshot(&mut a.config, &game, "", &middle, RemoteMode::LocalOnly).unwrap();

    assert_branch_never_shows_history_without_its_marker(&a, &before);
    assert_eq!(marker_at(a.repo(), "HEAD").unwrap()["generation"], 1);
}

#[test]
fn purging_a_game_moves_the_branch_once_straight_to_history_that_carries_its_marker() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let game = a.track("Slots");
    let other = a.track("Other");
    three_snapshots(&mut a, &game);
    a.write(&other, "x.sav", "1");
    a.sync(&other);
    let before = history(a.repo());

    save_game_manager::sync_engine::purge_game_backups(
        &mut a.config,
        &game,
        save_game_manager::sync_engine::GameTracking::RemoveGame,
        RemoteMode::LocalOnly,
    )
    .unwrap();

    assert_branch_never_shows_history_without_its_marker(&a, &before);
    assert_eq!(marker_at(a.repo(), "HEAD").unwrap()["generation"], 1);
}

#[test]
fn two_pcs_that_each_rewrite_the_history_end_up_on_one_history() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    three_snapshots(&mut a, &game);
    b.sync(&game);
    let all = snapshots(&a, &game);
    let (second, first) = (&all[1], &all[2]);

    // Offline, each deletes another snapshot: both count generation 1.
    delete_snapshot(
        &mut b.config,
        &game,
        "",
        &Revision::new(first.commit_hash.clone()),
        RemoteMode::LocalOnly,
    )
    .unwrap();
    delete_snapshot(
        &mut a.config,
        &game,
        "",
        &Revision::new(second.commit_hash.clone()),
        RemoteMode::PushAndPull,
    )
    .unwrap();
    assert_eq!(
        marker_at(a.repo(), "HEAD").unwrap()["generation"],
        marker_at(b.repo(), "HEAD").unwrap()["generation"],
        "both count the same generation"
    );
    assert_ne!(
        marker_at(a.repo(), "HEAD").unwrap()["rewrite_id"],
        marker_at(b.repo(), "HEAD").unwrap()["rewrite_id"],
        "but they are different rewrites"
    );

    b.sync(&game);
    a.sync(&game);
    b.sync(&game);

    assert_eq!(a.head(), b.head(), "one history on both PCs");
    assert_eq!(
        snapshots(&a, &game).len(),
        2,
        "one rewrite won; the other PC's deletion does not glue both histories together: {:?}",
        snapshots(&a, &game)
    );
    assert_eq!(
        git_in(a.repo(), &["rev-list", "--merges", "--count", "HEAD"]),
        "0",
        "no merge of the two rewrites"
    );
    assert_eq!(read_live(&a, &game), read_live(&b, &game));
}

fn read_live(pc: &Pc, id: &GameId) -> String {
    fs::read_to_string(pc.live(id, "slot.sav")).unwrap()
}

#[test]
fn snapshots_not_uploaded_yet_survive_following_another_pcs_compaction() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    three_snapshots(&mut a, &game);
    b.sync(&game);
    b.write(&game, "slot.sav", "b one");
    b.sync_here_only(&game);
    let labelled = newest_snapshot(&b, &game);
    set_save_state_label(&mut b.config, &game, &labelled, "b boss").unwrap();
    b.write(&game, "slot.sav", "b two");
    b.sync_here_only(&game);
    assert_eq!(by_machine(&b, &game, "b"), 2);

    save_game_manager::sync_engine::compact_snapshot_history_before(
        &mut a.config,
        chrono::Utc::now() + chrono::Duration::hours(1),
        RemoteMode::PushAndPull,
    )
    .unwrap();
    b.sync(&game);

    assert_eq!(
        by_machine(&b, &game, "b"),
        2,
        "both of this PC's snapshots are there"
    );
    let label = b
        .config
        .save_state_labels
        .iter()
        .find(|l| l.label == "b boss")
        .expect("the label is still there");
    assert!(
        commit_exists(&b, &label.commit_hash),
        "and names a snapshot that exists"
    );
    assert_eq!(read_live(&b, &game), "b two");
    a.sync(&game);
    assert_eq!(read_live(&a, &game), "b two", "the other PC receives them");
    b.sync(&game);
    a.sync(&game);
    assert_eq!(by_machine(&a, &game, "b"), 2, "and on the other PC as well");
}

fn shared_repository(root: &Path, name: &str, saved: &str) -> (Pc, String) {
    let cloud = bare_cloud(&root.join(name));
    let mut pc = Pc::new(&root.join(name), name, &cloud);
    let game = pc.track("Shared");
    pc.write(&game, "slot.sav", saved);
    pc.sync(&game);
    let url = format!("file://{}", cloud.display());
    (pc, url)
}

#[test]
fn two_shared_repositories_are_kept_apart_in_the_cache_and_never_merged() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("one")).unwrap();
    fs::create_dir_all(tmp.path().join("two")).unwrap();
    let (mut one, one_url) = shared_repository(tmp.path(), "one", "from one");
    let (_two, two_url) = shared_repository(tmp.path(), "two", "from two");
    let cache = tmp.path().join("cache");
    let nobody = AuthMethod::PersonalAccessToken {
        token: Secret::default(),
        github_username: String::new(),
    };
    let file = "steam/shared/slot.sav";

    let first = prepare_external_repo(&one_url, &cache, &nobody).unwrap();
    let second = prepare_external_repo(&two_url, &cache, &nobody).unwrap();

    assert_ne!(first, second, "one folder for each address");
    assert_eq!(read_file(&first.join(file)), "from one");
    assert_eq!(read_file(&second.join(file)), "from two");

    let game = one.config.games[0].id.clone();
    one.write(&game, "slot.sav", "one again");
    one.sync(&game);
    let first_again = prepare_external_repo(&one_url, &cache, &nobody).unwrap();
    assert_eq!(first_again, first, "the same address, the same folder");
    assert_eq!(read_file(&first.join(file)), "one again");
    assert_eq!(read_file(&second.join(file)), "from two");
}

fn read_file(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

/// One PC driven through the real command line, so that it can be stopped in the middle of a
/// pass. Its settings are in a file; `settings` edits them between runs.
#[cfg(unix)]
struct CommandLinePc {
    pc: Pc,
    home: PathBuf,
}

#[cfg(unix)]
impl CommandLinePc {
    fn new(pc: Pc, root: &Path) -> CommandLinePc {
        let home = root.join(&pc.config.machine_name).join("home");
        fs::create_dir_all(&home).unwrap();
        let cli = CommandLinePc { pc, home };
        cli.save();
        cli
    }

    fn settings_file(&self) -> PathBuf {
        self.home.join("config.json")
    }

    fn save(&self) {
        save_game_manager::config::save_config(&self.settings_file(), &self.pc.config)
            .unwrap();
    }

    /// Turns the cloud copy on or off in the settings file, leaving what the runs recorded.
    fn cloud_copy(&self, on: bool) {
        let mut settings =
            save_game_manager::config::load_config(&self.settings_file()).unwrap();
        settings.sync_enabled = on;
        save_game_manager::config::save_config(&self.settings_file(), &settings)
            .unwrap();
    }

    fn run(&self, args: &[&str], path: Option<&Path>) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_save_game_manager"));
        let search = std::env::var("PATH").unwrap_or_default();
        let search = match path {
            Some(dir) => format!("{}:{search}", dir.display()),
            None => search,
        };
        command
            .args(args)
            .env_clear()
            .env("PATH", search)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("xdg_config"))
            .env("XDG_DATA_HOME", self.home.join("xdg_data"))
            .env("XDG_RUNTIME_DIR", self.home.join("xdg_runtime"))
            .env("SAVEVAULT_DATA_DIR", self.home.join("data"))
            .env("SAVEVAULT_CONFIG", self.settings_file())
            .env("GIT_CONFIG_GLOBAL", self.home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("SV_WATCH_GITDIR", self.pc.repo().join(".git"));
        fs::write(self.home.join("gitconfig"), "").unwrap();
        command.output().expect("save_game_manager runs")
    }
}

/// A `git` that lets everything through, and kills the program that called it right after the
/// first command that moved the branch or began a merge: SaveVault stopped (a power cut, a
/// killed window) at the first moment the history was changed.
#[cfg(unix)]
fn git_that_stops_its_caller_at_the_first_history_change(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    fs::create_dir_all(dir).unwrap();
    let script = dir.join("git");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
REAL={real}
GITDIR="$SV_WATCH_GITDIR"
before=$("$REAL" --git-dir "$GITDIR" rev-parse -q --verify HEAD 2>/dev/null)
"$REAL" "$@"
status=$?
after=$("$REAL" --git-dir "$GITDIR" rev-parse -q --verify HEAD 2>/dev/null)
if [ "$before" != "$after" ] || [ -e "$GITDIR/MERGE_HEAD" ]; then
    kill -9 $PPID
    sleep 2
fi
exit $status
"#,
            real = real.trim()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    dir.to_path_buf()
}

#[cfg(unix)]
fn was_killed(out: &std::process::Output) -> bool {
    use std::os::unix::process::ExitStatusExt;
    out.status.signal() == Some(9)
}

#[cfg(unix)]
fn text(out: &std::process::Output) -> String {
    format!(
        "exit {:?}\n{}\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[cfg(unix)]
#[test]
fn a_pass_stopped_in_the_middle_of_a_merge_does_not_undo_what_the_other_pc_saved() {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let slots = a.track("Slots");
    let other = a.track("Other");
    a.write(&slots, "slot.sav", "from a 1");
    a.write(&other, "x.sav", "other 1");
    a.sync(&slots);
    a.sync(&other);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    b.track("Slots");
    b.track("Other");
    let b = CommandLinePc::new(b, tmp.path());
    assert!(b.run(&["--sync-all"], None).status.success());
    a.write(&slots, "slot.sav", "from a 2");
    a.sync(&slots);
    b.pc.write(&other, "x.sav", "other 2");
    b.cloud_copy(false);
    assert!(b.run(&["--sync-all"], None).status.success());
    b.cloud_copy(true);

    let wrapper = git_that_stops_its_caller_at_the_first_history_change(
        &tmp.path().join("wrapper"),
    );
    let stopped = b.run(&["--sync-all"], Some(&wrapper));
    assert!(
        was_killed(&stopped),
        "the pass was stopped: {}",
        text(&stopped)
    );

    // Playing on while offline: this pass has something new to save.
    b.pc.write(&other, "x.sav", "other 3");
    b.cloud_copy(false);
    let offline = b.run(&["--sync-all"], None);
    b.cloud_copy(true);
    let online = b.run(&["--sync-all"], None);
    a.sync(&slots);
    a.sync(&other);

    assert!(offline.status.code().is_some(), "{}", text(&offline));
    assert!(online.status.code().is_some(), "{}", text(&online));
    for (name, repo) in [("cloud", cloud.as_path()), ("this PC", b.pc.repo())] {
        let rev = if name == "cloud" { "main" } else { "HEAD" };
        let slot = git_in(repo, &["show", &format!("{rev}:steam/slots/slot.sav")]);
        let x = git_in(repo, &["show", &format!("{rev}:steam/other/x.sav")]);
        assert_eq!(slot, "from a 2", "the {name} lost what the other PC saved");
        assert_eq!(x, "other 3", "the {name} lost what this PC saved");
    }
    assert_eq!(
        fs::read_to_string(b.pc.live(&slots, "slot.sav")).unwrap(),
        "from a 2"
    );
    assert_eq!(
        git_in(b.pc.repo(), &["status", "--porcelain"]),
        "",
        "nothing is left half done in the repository folder"
    );
}

#[cfg(unix)]
#[test]
fn a_rewrite_stopped_right_after_the_branch_moved_has_its_marker_and_other_pcs_keep_the_deletion()
 {
    let tmp = TempDir::new().unwrap();
    let cloud = bare_cloud(tmp.path());
    let mut a = Pc::new(tmp.path(), "a", &cloud);
    let slots = a.track("Slots");
    three_snapshots(&mut a, &slots);
    let mut b = Pc::new(tmp.path(), "b", &cloud);
    b.track("Slots");
    let b = CommandLinePc::new(b, tmp.path());
    assert!(b.run(&["--sync-all"], None).status.success());
    let before = history(b.pc.repo());
    std::thread::sleep(std::time::Duration::from_millis(1200));

    let wrapper = git_that_stops_its_caller_at_the_first_history_change(
        &tmp.path().join("wrapper"),
    );
    let stopped = b.run(&["--compact-history", "0"], Some(&wrapper));

    assert!(
        was_killed(&stopped),
        "the compaction was stopped: {}",
        text(&stopped)
    );
    assert_branch_never_shows_history_without_its_marker(&b.pc, &before);
    assert_eq!(marker_at(b.pc.repo(), "HEAD").unwrap()["generation"], 1);

    let next = b.run(&["--sync-all"], None);
    a.sync(&slots);
    assert!(next.status.code().is_some(), "{}", text(&next));
    assert_eq!(
        marker_at(&cloud, "main").unwrap()["generation"],
        1,
        "the cloud follows"
    );
    assert_eq!(
        snapshots(&a, &slots).len(),
        snapshots(&b.pc, &slots).len(),
        "both PCs hold the compacted history"
    );
    assert!(
        snapshots(&a, &slots).len() < 3,
        "the old snapshots were not merged back"
    );
    assert_eq!(
        git_in(b.pc.repo(), &["status", "--porcelain"]),
        "",
        "nothing is left half done in the repository folder"
    );
}

fn labels(pc: &Pc) -> std::collections::BTreeMap<(String, String), String> {
    pc.config
        .save_state_labels
        .iter()
        .map(|l| {
            (
                (l.game_id.to_string(), l.commit_hash.clone()),
                l.label.clone(),
            )
        })
        .collect()
}

fn stored_files(pc: &Pc, folder: &str) -> String {
    git_in(pc.repo(), &["ls-tree", "-r", "HEAD", folder])
}

/// Two PCs through a busy week: back up, edit and sync, label a snapshot, relabel it, make a
/// profile and delete it again. Both have synced everything at the end.
fn a_busy_week(tmp: &Path) -> (Pc, Pc, PathBuf, GameId) {
    let cloud = bare_cloud(tmp);
    let mut a = Pc::new(tmp, "a", &cloud);
    let mut b = Pc::new(tmp, "b", &cloud);
    let game = a.track("Slots");
    b.track("Slots");
    a.write(&game, "slot.sav", "1");
    a.sync(&game);
    b.sync(&game);
    a.write(&game, "slot.sav", "2");
    a.sync(&game);
    b.sync(&game);
    let first = newest_snapshot(&a, &game);
    set_save_state_label(&mut a.config, &game, &first, "boss").unwrap();
    a.write(&game, "slot.sav", "3");
    a.sync(&game);
    b.sync(&game);
    let alt =
        create_profile(&mut a.config, &game, "Alt", "", ProfileStart::CopyOfCurrent)
            .unwrap();
    a.sync(&game);
    b.sync(&game);
    set_save_state_label(&mut a.config, &game, &first, "boss, second try").unwrap();
    delete_profile(&mut a.config, &game, &alt).unwrap();
    a.write(&game, "slot.sav", "4");
    for _ in 0..2 {
        a.sync(&game);
        b.sync(&game);
    }
    (a, b, cloud, game)
}

#[test]
fn two_pcs_back_up_edit_sync_relabel_and_delete_a_profile_and_end_up_the_same() {
    let tmp = TempDir::new().unwrap();

    let (a, b, _cloud, game) = a_busy_week(tmp.path());

    assert_eq!(read_live(&a, &game), "4");
    assert_eq!(read_live(&b, &game), "4");
    assert_eq!(labels(&a), labels(&b));
    assert_eq!(
        labels(&b).values().collect::<Vec<_>>(),
        vec!["boss, second try"]
    );
    assert!(profile_names(&a, &game).is_empty());
    assert!(profile_names(&b, &game).is_empty());
    assert_eq!(a.config.catalog_tombstones, b.config.catalog_tombstones);
    assert_eq!(a.config.catalog_tombstones.len(), 1);
    assert_eq!(
        stored_files(&a, "steam/slots"),
        stored_files(&b, "steam/slots")
    );
    assert!(
        !stored_files(&a, "steam/slots").contains("@sgm_profiles"),
        "the deleted profile's files are gone from the repository"
    );
}

#[test]
fn a_fresh_pc_pulls_the_catalog_and_restores_all_without_what_was_deleted() {
    let tmp = TempDir::new().unwrap();
    let (a, _b, cloud, game) = a_busy_week(tmp.path());
    let mut fresh = Pc::new(tmp.path(), "fresh", &cloud);

    let added =
        save_game_manager::sync_engine::pull_cloud_catalog(&mut fresh.config).unwrap();
    assert_eq!(added, vec![game.clone()]);
    assert!(
        fresh.game(&game).is_placeholder(),
        "known, not located here yet"
    );
    let fallback = tmp.path().join("fresh").join("restored");
    let restored = save_game_manager::portability::reinstate_full_structure(
        &mut fresh.config,
        None,
        &fallback,
        save_game_manager::overwrite::RunningGames::Known(&Default::default()),
    )
    .unwrap();

    assert_eq!(restored.games_reinstated, 1, "{:?}", restored.skipped);
    assert_eq!(read_live(&fresh, &game), "4");
    assert!(fresh.live(&game, "slot.sav").starts_with(&fallback));
    assert_eq!(labels(&fresh), labels(&a));
    assert!(
        profile_names(&fresh, &game).is_empty(),
        "the deleted profile is not restored"
    );
    assert_eq!(fresh.config.catalog_tombstones, a.config.catalog_tombstones);
}
