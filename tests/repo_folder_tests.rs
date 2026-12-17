//! Which folders SaveVault keeps its repository in: one that is somebody's own git project is
//! refused and never touched, an empty or new folder is fine, and a repository an older
//! version made is still recognised.

use save_game_manager::config::{default_config, save_config};
use save_game_manager::git_ops::{
    IndexLockCleanup, UnfinishedStep, clear_stale_index_lock, commit_all_if_changed,
    discard_uncommitted_under, init_or_open_local_repo, integrate_remote,
    settle_unfinished_step,
};
use save_game_manager::instance::JobLock;
use save_game_manager::models::{AppConfig, GameEntry, GameId, Provider, RemoteMode};
use save_game_manager::sync_engine::{
    SyncOptions, compact_snapshot_history_before, sync_games,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const SV_BIN: &str = env!("CARGO_BIN_EXE_save_game_manager");

/// Runs git in `dir` as somebody who is not SaveVault.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Someone",
            "-c",
            "user.email=someone@example.com",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A programmer's project: committed work, an ignored `.env`, and work not yet committed
/// (an edited file, a new file and a staged one).
fn someones_project(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    write(&dir.join(".gitignore"), ".env\n");
    write(&dir.join("src/main.rs"), "fn main() {}\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "Add the program"]);
    write(&dir.join(".env"), "TOKEN=do-not-upload\n");
    write(&dir.join("src/main.rs"), "fn main() { todo!() }\n");
    write(&dir.join("notes.txt"), "half finished\n");
    write(&dir.join("staged.txt"), "staged\n");
    git(dir, &["add", "staged.txt"]);
}

/// Everything a refused folder must keep: the files, git's view of them, and its settings.
fn fingerprint(dir: &Path) -> String {
    fn walk(dir: &Path, base: &Path, into: &mut Vec<String>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap().display().to_string();
            if rel == ".git/index" || rel.starts_with(".git/objects") {
                continue;
            }
            if path.is_dir() {
                into.push(format!("dir {rel}"));
                walk(&path, base, into);
            } else {
                into.push(format!("{rel}: {:?}", fs::read(&path).unwrap()));
            }
        }
    }
    let mut lines = Vec::new();
    walk(dir, dir, &mut lines);
    lines.push(git(dir, &["status", "--porcelain", "--ignored"]));
    lines.push(git(dir, &["rev-parse", "HEAD"]));
    lines.join("\n")
}

fn config_for(repo: &Path, saves: &Path) -> AppConfig {
    fs::create_dir_all(saves).unwrap();
    fs::write(saves.join("slot.sav"), "1").unwrap();
    let mut config = default_config();
    config.local_repo_path = repo.to_path_buf();
    config.games.push(GameEntry {
        id: GameId::new("steam:alpha"),
        name: "Alpha".into(),
        game_slug: "alpha".into(),
        provider: Provider::Steam,
        save_dir: saves.to_path_buf(),
        enabled: true,
        ..Default::default()
    });
    config
}

fn marker(repo: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", "--local", "--get", "savevault.repository"])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run_sv(tmp: &Path, args: &[&str]) -> Output {
    Command::new(SV_BIN)
        .args(args)
        .env("HOME", tmp)
        .env("XDG_CONFIG_HOME", tmp.join("xdg_config"))
        .env("XDG_DATA_HOME", tmp.join("xdg_data"))
        .env("SAVEVAULT_DATA_DIR", tmp.join("data"))
        .env("SAVEVAULT_CONFIG", tmp.join("config/config.json"))
        .env("XDG_RUNTIME_DIR", tmp.join("runtime"))
        .output()
        .expect("failed to execute save_game_manager")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_folder_that_is_someones_git_project_is_refused_and_left_exactly_as_it_was() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("project");
    someones_project(&project);
    let before = fingerprint(&project);
    let mut config = config_for(&project, &tmp.path().join("saves"));
    let old_lock = project.join(".git/index.lock");
    fs::write(&old_lock, "").unwrap();
    fs::File::options()
        .write(true)
        .open(&old_lock)
        .unwrap()
        .set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(7200),
        )
        .unwrap();
    let job = JobLock::try_acquire_at(&tmp.path().join("job.lock")).unwrap();
    let before_with_lock = fingerprint(&project);

    let refusals = [
        init_or_open_local_repo(&project, None).err(),
        commit_all_if_changed(&project, "SaveVault commit").err(),
        discard_uncommitted_under(&project, &[PathBuf::from("src")]).err(),
        integrate_remote(&project, "pc").err(),
        sync_games(
            &mut config,
            &[GameId::new("steam:alpha")],
            SyncOptions::default(),
        )
        .err(),
        compact_snapshot_history_before(
            &mut config,
            chrono::Utc::now(),
            RemoteMode::LocalOnly,
        )
        .err(),
    ];

    for (step, refusal) in refusals.iter().enumerate() {
        let refusal = refusal
            .as_ref()
            .unwrap_or_else(|| panic!("step {step} ran"));
        let message = format!("{refusal:#}");
        assert!(message.contains("did not create"), "step {step}: {message}");
        assert!(message.contains("project"), "step {step}: {message}");
    }
    let lock = clear_stale_index_lock(&project, &job).unwrap();
    assert_eq!(lock, IndexLockCleanup::LeftAlone);
    assert!(old_lock.exists(), "the lock file of somebody's git stays");
    assert_eq!(fingerprint(&project), before_with_lock);
    fs::remove_file(&old_lock).unwrap();
    assert_eq!(fingerprint(&project), before);
    assert_eq!(marker(&project), None, "SaveVault did not claim the folder");
    assert_eq!(
        fs::read_to_string(project.join(".env")).unwrap(),
        "TOKEN=do-not-upload\n"
    );
}

#[test]
fn the_command_line_refuses_someones_project_says_why_and_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("project");
    someones_project(&project);
    let config = config_for(&project, &tmp.path().join("saves"));
    save_config(&tmp.path().join("config/config.json"), &config).unwrap();
    let before = fingerprint(&project);

    for args in [
        &["--sync-all"][..],
        &["--sync", "alpha"][..],
        &["--compact-history", "1"][..],
        &["--delete-backup", "alpha"][..],
    ] {
        let out = run_sv(tmp.path(), args);

        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr(&out));
        let text = stderr(&out);
        assert!(text.contains("did not create"), "{args:?}: {text}");
        assert!(text.contains("Settings > Cloud"), "{args:?}: {text}");
    }
    assert_eq!(fingerprint(&project), before);

    let doctor = run_sv(tmp.path(), &["--doctor"]);

    assert_eq!(doctor.status.code(), Some(3), "{}", stderr(&doctor));
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("did not create"));
    assert_eq!(fingerprint(&project), before);
}

#[test]
fn an_empty_folder_and_a_new_folder_are_fine_and_become_savevaults_own() {
    let tmp = TempDir::new().unwrap();
    let empty = tmp.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let new = tmp.path().join("not/there/yet");

    for repo in [&empty, &new] {
        init_or_open_local_repo(repo, None).unwrap();

        assert_eq!(marker(repo).as_deref(), Some("true"), "{}", repo.display());
        let mut config = config_for(repo, &tmp.path().join("saves"));
        let outcome = sync_games(
            &mut config,
            &[GameId::new("steam:alpha")],
            SyncOptions::default(),
        )
        .unwrap();
        assert_eq!(outcome.synced_games, 1);
    }
}

#[test]
fn a_repository_an_older_version_made_is_accepted_and_marked_from_then_on() {
    let tmp = TempDir::new().unwrap();
    let with_catalog = tmp.path().join("with_catalog");
    fs::create_dir_all(&with_catalog).unwrap();
    git(&with_catalog, &["init", "-q", "-b", "main"]);
    write(&with_catalog.join("sgm_repo_metadata.json"), "{}");
    write(&with_catalog.join("steam/alpha/slot.sav"), "1");
    git(&with_catalog, &["add", "-A"]);
    git(
        &with_catalog,
        &["commit", "-q", "-m", "A message of no known shape"],
    );
    let with_history = tmp.path().join("with_history");
    fs::create_dir_all(&with_history).unwrap();
    git(&with_history, &["init", "-q", "-b", "main"]);
    write(&with_history.join("steam/alpha/slot.sav"), "1");
    git(&with_history, &["add", "-A"]);
    git(
        &with_history,
        &["commit", "-q", "-m", "Sync Alpha\n\nMachine: old-pc"],
    );

    let with_attributes = tmp.path().join("with_attributes");
    fs::create_dir_all(&with_attributes).unwrap();
    git(&with_attributes, &["init", "-q", "-b", "main"]);
    write(
        &with_attributes.join(".gitattributes"),
        "*.sgm_part.* binary\n*.sav binary\n*.bin binary\n",
    );
    write(&with_attributes.join("alpha/slot.sav"), "1");
    git(&with_attributes, &["add", "-A"]);
    git(&with_attributes, &["commit", "-q", "-m", "snapshot"]);

    for repo in [&with_catalog, &with_history, &with_attributes] {
        assert_eq!(marker(repo), None);

        init_or_open_local_repo(repo, None)
            .unwrap_or_else(|err| panic!("{}: {err:#}", repo.display()));

        assert_eq!(marker(repo).as_deref(), Some("true"), "{}", repo.display());
    }
}

#[test]
fn a_repository_with_no_commit_and_no_file_in_it_is_fine() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("fresh");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);

    init_or_open_local_repo(&repo, None).unwrap();

    assert_eq!(marker(&repo).as_deref(), Some("true"));
}

#[test]
fn a_git_project_with_no_commit_yet_but_files_in_it_is_still_refused() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("new_project");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    write(&repo.join("todo.txt"), "first draft\n");

    let refused = init_or_open_local_repo(&repo, None);

    assert!(refused.is_err());
    assert_eq!(
        fs::read_to_string(repo.join("todo.txt")).unwrap(),
        "first draft\n"
    );
    assert_eq!(marker(&repo), None);
}

/// A folder somebody keeps their own files in: documents, pictures, no git at all.
fn documents_folder(dir: &Path) {
    write(&dir.join("notes.txt"), "shopping list\n");
    write(&dir.join("taxes/2025.pdf"), "not a pdf\n");
    write(&dir.join("photos/holiday.jpg"), "jpeg\n");
}

/// Everything in a folder without git: names and contents.
fn fingerprint_without_git(dir: &Path) -> String {
    fn walk(dir: &Path, base: &Path, into: &mut Vec<String>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap().display().to_string();
            if path.is_dir() {
                into.push(format!("dir {rel}"));
                walk(&path, base, into);
            } else {
                into.push(format!("{rel}: {:?}", fs::read(&path).unwrap()));
            }
        }
    }
    let mut lines = Vec::new();
    walk(dir, dir, &mut lines);
    lines.join("\n")
}

#[test]
fn a_folder_full_of_somebodys_files_and_no_git_is_refused_and_left_exactly_as_it_was() {
    let tmp = TempDir::new().unwrap();
    let documents = tmp.path().join("Documents");
    documents_folder(&documents);
    let before = fingerprint_without_git(&documents);
    let mut config = config_for(&documents, &tmp.path().join("saves"));

    let refusals = [
        init_or_open_local_repo(&documents, None).err(),
        commit_all_if_changed(&documents, "SaveVault commit").err(),
        sync_games(
            &mut config,
            &[GameId::new("steam:alpha")],
            SyncOptions::default(),
        )
        .err(),
    ];

    for (step, refusal) in refusals.iter().enumerate() {
        let refusal = refusal
            .as_ref()
            .unwrap_or_else(|| panic!("step {step} ran"));
        let message = format!("{refusal:#}");
        assert!(message.contains("Documents"), "step {step}: {message}");
        assert!(message.contains("empty"), "step {step}: {message}");
        assert!(
            message.contains("Settings > Cloud"),
            "step {step}: {message}"
        );
    }
    assert!(
        !documents.join(".git").exists(),
        "no repository was started there"
    );
    assert_eq!(fingerprint_without_git(&documents), before);
}

#[test]
fn the_command_line_refuses_a_folder_of_somebodys_files_and_doctor_says_why() {
    let tmp = TempDir::new().unwrap();
    let documents = tmp.path().join("Documents");
    documents_folder(&documents);
    let before = fingerprint_without_git(&documents);
    let config = config_for(&documents, &tmp.path().join("saves"));
    save_config(&tmp.path().join("config/config.json"), &config).unwrap();

    let sync = run_sv(tmp.path(), &["--sync-all"]);
    let doctor = run_sv(tmp.path(), &["--doctor"]);

    assert_eq!(sync.status.code(), Some(1), "{}", stderr(&sync));
    assert!(stderr(&sync).contains("Documents"), "{}", stderr(&sync));
    assert_eq!(doctor.status.code(), Some(3), "{}", stderr(&doctor));
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("empty"));
    assert_eq!(fingerprint_without_git(&documents), before);
}

#[test]
fn a_folder_that_holds_only_what_savevault_writes_is_fine() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    write(&repo.join(".gitattributes"), "* -text -diff -merge\n");
    write(&repo.join("sgm_repo_metadata.json"), "{}");

    init_or_open_local_repo(&repo, None).unwrap();

    assert_eq!(marker(&repo).as_deref(), Some("true"));
}

/// A repository SaveVault made, with a folder inside it whose own `.git` is broken.
fn damaged_git_inside_a_savevault_repository(tmp: &Path) -> (PathBuf, PathBuf) {
    let outer = tmp.join("dotfiles");
    init_or_open_local_repo(&outer, None).unwrap();
    write(&outer.join("bashrc"), "export A=1\n");
    git(&outer, &["add", "-A"]);
    git(&outer, &["commit", "-q", "-m", "dotfiles\n\nMachine: pc"]);
    let inner = outer.join("data/repo");
    fs::create_dir_all(inner.join(".git")).unwrap();
    write(&inner.join(".git/HEAD"), "garbage\n");
    write(&inner.join("steam/alpha/slot.sav"), "1");
    (outer, inner)
}

#[test]
fn a_damaged_git_folder_is_reported_and_never_replaced_by_the_repository_around_it() {
    let tmp = TempDir::new().unwrap();
    let (outer, inner) = damaged_git_inside_a_savevault_repository(tmp.path());
    let outer_before = fingerprint(&outer);
    let inner_before = fingerprint_without_git(&inner);

    let refusals = [
        init_or_open_local_repo(&inner, Some("https://example.com/x.git")).err(),
        commit_all_if_changed(&inner, "SaveVault commit").err(),
        integrate_remote(&inner, "pc").err(),
    ];

    for (step, refusal) in refusals.iter().enumerate() {
        let refusal = refusal
            .as_ref()
            .unwrap_or_else(|| panic!("step {step} ran"));
        let message = format!("{refusal:#}");
        assert!(message.contains("damaged"), "step {step}: {message}");
        assert!(
            message.contains(&inner.display().to_string()),
            "step {step}: {message}"
        );
    }
    assert_eq!(
        fingerprint(&outer),
        outer_before,
        "the outer repository is untouched"
    );
    assert_eq!(fingerprint_without_git(&inner), inner_before);
}

#[test]
fn a_damaged_git_folder_is_not_taken_for_savevaults_own_even_when_the_outer_one_is() {
    let tmp = TempDir::new().unwrap();
    let (_outer, inner) = damaged_git_inside_a_savevault_repository(tmp.path());

    let verdict = save_game_manager::repo_folder::check_folder(&inner);

    let message = verdict
        .expect_err("a broken .git is not usable")
        .to_string();
    assert!(message.contains("damaged"), "{message}");
}

#[test]
fn a_job_opening_in_someones_project_or_a_damaged_folder_puts_nothing_back() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("project");
    someones_project(&project);
    let (outer, inner) = damaged_git_inside_a_savevault_repository(tmp.path());
    write(&outer.join("uncommitted.txt"), "the owner's own work\n");
    let job = JobLock::try_acquire_at(&tmp.path().join("job.lock")).unwrap();
    let project_before = fingerprint(&project);
    let outer_before = fingerprint(&outer);

    let in_project = settle_unfinished_step(&project, &job);
    let in_damaged = settle_unfinished_step(&inner, &job);

    assert_eq!(in_project.unwrap(), UnfinishedStep::Nothing);
    assert_eq!(in_damaged.unwrap(), UnfinishedStep::Nothing);
    assert_eq!(
        fingerprint(&project),
        project_before,
        "uncommitted work is still there"
    );
    assert_eq!(
        fingerprint(&outer),
        outer_before,
        "so is the outer repository's"
    );
}
