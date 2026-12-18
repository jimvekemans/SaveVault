//! Backups in the player's own cloud storage: `--storage-connect`, `--storage-disconnect`,
//! `--storage-backup`, `--storage-list`, `--storage-download`.

use super::commands::Invocation;
use super::{
    CliError, CliResult, Exit, Output, arg, interrupt, job_lock, load, load_for_update,
    print_json,
};
use crate::browser::open_external_url;
use crate::cloud_storage::{
    BackupStore, CloudStorageSettings, Preparation, PreparedBackup, SendReport,
    SendRequest, SignInSession, StorageError, StorageProviderKind, StoredBackup,
    TransferProgress, TransferWatch, WhenUnchanged, download_backup, find_backup,
    prepare_backup,
};
use crate::context::AppContext;
use crate::models::AppConfig;
use crate::sync_engine::human_bytes;
use chrono::{Local, Utc};
use std::cell::Cell;
use std::path::{Path, PathBuf};

/// A transfer the player stopped ends like every command that is stopped.
impl From<StorageError> for CliError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::Stopped | StorageError::SignInCancelled { .. } => {
                Self::Interrupted
            }
            other => Self::Runtime(other.into()),
        }
    }
}

pub(super) fn run_connect(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let wanted = arg(args, 1, "provider")?;
    let kind = StorageProviderKind::from_slug(wanted).ok_or_else(|| {
        let known = StorageProviderKind::ALL.map(StorageProviderKind::slug);
        CliError::Usage(format!(
            "Unknown storage provider '{wanted}'. Known: {}.",
            known.join(", ")
        ))
    })?;
    let (loaded, mut config) = load_for_update(ctx)?;
    let account = ctx.storage_providers().get(kind)?.sign_in(&SignInSession {
        open_page: &show_sign_in_page,
        stop_requested: &interrupt::requested,
        own_client: config.cloud_storage.google_client.as_ref(),
    })?;
    let label = account.label.clone();
    config.cloud_storage.connect(account);
    loaded.save(ctx, &config)?;
    outln!("Connected to {kind} as {label}. Make a backup with --storage-backup.");
    Ok(Exit::Success)
}

fn show_sign_in_page(address: &str) {
    eprintln!("Sign in in your browser. If it does not open, go to: {address}");
    open_external_url(address);
}

pub(super) fn run_disconnect(ctx: &AppContext) -> CliResult<Exit> {
    let (loaded, mut config) = load_for_update(ctx)?;
    let Some(account) = config.cloud_storage.disconnect() else {
        outln!("No cloud storage was connected.");
        return Ok(Exit::Success);
    };
    loaded.save(ctx, &config)?;
    outln!(
        "Forgot {} ({}) on this PC. The backups in it are still there. To withdraw SaveVault's access everywhere: {}",
        account.provider,
        account.label,
        account.provider.manage_access_url()
    );
    Ok(Exit::Success)
}

pub(super) fn run_backup(inv: &Invocation<'_>) -> CliResult<Exit> {
    let when_unchanged = if inv.has_option("--force") {
        WhenUnchanged::BackUpAnyway
    } else {
        WhenUnchanged::Skip
    };
    back_up(inv.ctx, when_unchanged, inv.flags.output)
}

fn back_up(
    ctx: &AppContext,
    when_unchanged: WhenUnchanged,
    output: Output,
) -> CliResult<Exit> {
    let (_, config) = load(ctx)?;
    // Before anything is packed: without an account there is nowhere to send it.
    let store = open_store(ctx, &config)?;
    let backup = match pack_history(ctx, when_unchanged)? {
        Preparation::Ready(backup) => backup,
        Preparation::NothingToBackUp => {
            return report_skipped(
                output,
                "There are no snapshots yet. Make some with --sync-all.",
            );
        }
        Preparation::AlreadyBackedUp(last) => {
            note_in_settings(ctx, |settings| {
                settings.last_checked_at = Some(Utc::now());
            })?;
            return report_skipped(
                output,
                &format!(
                    "Nothing changed since {}. Use --force to back up anyway.",
                    last.name
                ),
            );
        }
    };
    let report = send(store.as_ref(), &backup, config.cloud_storage.keep, output)?;
    note_in_settings(ctx, |settings| report.record_in(settings))?;
    print_report(&report, output)
}

/// Only packing holds the job lock: an upload may take long, and a game that starts or ends
/// meanwhile must not wait for it.
fn pack_history(
    ctx: &AppContext,
    when_unchanged: WhenUnchanged,
) -> CliResult<Preparation> {
    let _lock = job_lock(ctx)?;
    let (_, config) = load(ctx)?;
    let staging_dir = ctx.paths().storage_staging_dir();
    Ok(prepare_backup(&config, &staging_dir, when_unchanged)?)
}

fn send(
    store: &dyn BackupStore,
    backup: &PreparedBackup,
    keep: u32,
    output: Output,
) -> Result<SendReport, StorageError> {
    let details = backup.details();
    output.progress(&format!(
        "Uploading {} ({})...",
        details.name,
        human_bytes(details.size_bytes)
    ));
    let printer = ProgressPrinter::default();
    SendRequest {
        store,
        backup,
        keep,
        watch: &TransferWatch {
            on_progress: &|progress| printer.show(progress, output),
            stop_requested: &interrupt::requested,
        },
    }
    .run()
}

/// Prints every further tenth of a transfer.
#[derive(Default)]
struct ProgressPrinter {
    tenths_shown: Cell<u8>,
}

impl ProgressPrinter {
    fn show(&self, progress: TransferProgress, output: Output) {
        let tenths = (progress.fraction() * 10.0) as u8;
        if tenths > self.tenths_shown.replace(tenths) {
            output.progress(&format!("  {}0%", tenths));
        }
    }
}

/// Puts a change to the bookkeeping onto the settings as they are now.
fn note_in_settings(
    ctx: &AppContext,
    change: impl Fn(&mut CloudStorageSettings),
) -> CliResult<()> {
    let (loaded, mut config) = load_for_update(ctx)?;
    change(&mut config.cloud_storage);
    loaded.save(ctx, &config)?;
    Ok(())
}

fn report_skipped(output: Output, why: &str) -> CliResult<Exit> {
    match output {
        Output::Text => outln!("{why}"),
        Output::Json => {
            print_json(&serde_json::json!({ "backed_up": false, "reason": why }))?
        }
    }
    Ok(Exit::Success)
}

fn print_report(report: &SendReport, output: Output) -> CliResult<Exit> {
    if output == Output::Json {
        print_json(&serde_json::json!({
            "backed_up": true,
            "backup": report.stored,
            "moved_to_trash": report.trashed,
            "cleanup_problem": report.cleanup_problem,
        }))?;
    } else {
        outln!("Backed up as {}.", report.stored.details.name);
        for name in &report.trashed {
            outln!("Moved to the trash: {name}");
        }
    }
    let Some(problem) = &report.cleanup_problem else {
        return Ok(Exit::Success);
    };
    eprintln!(
        "The backup is stored, but older ones could not be cleaned up: {problem}"
    );
    Ok(Exit::NeedsAttention)
}

pub(super) fn print_backups(ctx: &AppContext, output: Output) -> CliResult<Exit> {
    let (_, config) = load(ctx)?;
    let backups = open_store(ctx, &config)?.list()?;
    if output == Output::Json {
        print_json(&serde_json::json!({ "backups": backups }))?;
        return Ok(Exit::Success);
    }
    if backups.is_empty() {
        outln!("No backups yet. Make one with --storage-backup.");
    }
    for backup in &backups {
        outln!("{}", describe_backup(backup));
    }
    Ok(Exit::Success)
}

fn describe_backup(backup: &StoredBackup) -> String {
    format!(
        "{}  {:>9}  {:<16} {}",
        backup
            .created_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M"),
        human_bytes(backup.details.size_bytes),
        backup.details.machine,
        backup.details.name
    )
}

pub(super) fn run_download(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let wanted = arg(args, 1, "backup")?;
    let destination = PathBuf::from(arg(args, 2, "file")?);
    let (_, config) = load(ctx)?;
    fetch(open_store(ctx, &config)?.as_ref(), wanted, &destination)?;
    outln!(
        "Saved as {path}. Restore from it with: --reinstate \"{path}\"",
        path = destination.display()
    );
    Ok(Exit::Success)
}

fn fetch(
    store: &dyn BackupStore,
    wanted: &str,
    destination: &Path,
) -> Result<(), StorageError> {
    let backups = store.list()?;
    let backup = find_backup(&backups, wanted)?;
    outln!(
        "Downloading {} ({})...",
        backup.details.name,
        human_bytes(backup.details.size_bytes)
    );
    let printer = ProgressPrinter::default();
    download_backup(
        store,
        backup,
        destination,
        &TransferWatch {
            on_progress: &|progress| printer.show(progress, Output::Text),
            stop_requested: &interrupt::requested,
        },
    )
}

fn open_store(
    ctx: &AppContext,
    config: &AppConfig,
) -> Result<Box<dyn BackupStore>, StorageError> {
    ctx.storage_providers()
        .open(config.cloud_storage.account.as_ref())
}

/// One line for `--explain-config` and `--doctor`.
pub(super) fn describe_settings(settings: &CloudStorageSettings) -> String {
    let Some(account) = &settings.account else {
        return "(not connected)".into();
    };
    let last = settings.last_backup.as_ref().map_or_else(
        || "no backup yet".to_string(),
        |last| {
            format!(
                "last backup {}",
                last.created_at.format("%Y-%m-%d %H:%M UTC")
            )
        },
    );
    format!(
        "{} as {} ({}, keeps {}, {last})",
        account.provider,
        account.label,
        settings.schedule.display_name().to_lowercase(),
        settings.keep
    )
}

pub(super) fn describe_settings_as_json(
    settings: &CloudStorageSettings,
) -> serde_json::Value {
    serde_json::json!({
        "provider": settings.account.as_ref().map(|account| account.provider),
        "account": settings.account.as_ref().map(|account| &account.label),
        "signed_in": settings.account.is_some() && settings.missing_sign_in().is_none(),
        "schedule": settings.schedule,
        "keep": settings.keep,
        "last_backup": settings.last_backup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud_storage::StorageProviders;
    use crate::cloud_storage::testing::FakeStorage;
    use crate::config::{default_config, save_config, secrets_path_for};
    use crate::context::{AppPaths, LiveConfigStore, PathSource, ResolvedAppPaths};
    use crate::git_ops::{commit_all_if_changed, init_or_open_local_repo};
    use std::fs;
    use std::sync::Arc;
    use tempfile::TempDir;

    struct Pc {
        home: TempDir,
        ctx: AppContext,
        storage: FakeStorage,
    }

    impl Pc {
        fn new() -> Self {
            let home = TempDir::new().unwrap();
            let data_dir = home.path().join("data");
            let paths = AppPaths {
                config_path: home.path().join("config.json"),
                db_dir: data_dir.join("detection"),
                log_dir: data_dir.join("logs"),
                data_dir,
            };
            let mut config = default_config();
            config.local_repo_path = paths.data_dir.join("repo");
            config.machine_name = "attic".into();
            init_or_open_local_repo(&config.local_repo_path, None).unwrap();
            save_config(&paths.config_path, &config).unwrap();
            let storage = FakeStorage::default();
            let ctx = AppContext::builder()
                .paths(ResolvedAppPaths {
                    paths,
                    config_source: PathSource::CliFlag,
                    data_dir_source: PathSource::Default,
                })
                .config_store(Arc::new(LiveConfigStore))
                .storage_providers(StorageProviders::new(vec![Arc::new(
                    storage.clone(),
                )]))
                .build()
                .unwrap();
            Self { home, ctx, storage }
        }

        /// Connected without opening a browser.
        fn connected() -> Self {
            let pc = Self::new();
            note_in_settings(&pc.ctx, |settings| {
                settings.connect(FakeStorage::account());
            })
            .unwrap();
            pc
        }

        fn config(&self) -> AppConfig {
            load(&self.ctx).unwrap().1
        }

        fn snapshot(&self, progress: &str) {
            let repo = self.config().local_repo_path;
            fs::create_dir_all(repo.join("steam/hades")).unwrap();
            fs::write(repo.join("steam/hades/save.dat"), progress).unwrap();
            commit_all_if_changed(&repo, progress).unwrap();
        }

        fn back_up(&self) -> CliResult<Exit> {
            back_up(&self.ctx, WhenUnchanged::Skip, Output::Text)
        }
    }

    #[test]
    fn the_sign_in_is_kept_in_the_secrets_file_and_disconnecting_removes_it() {
        let pc = Pc::connected();
        let config_path = pc.ctx.paths().config_path.clone();
        let secrets_path = secrets_path_for(&config_path);

        assert!(
            !fs::read_to_string(&config_path)
                .unwrap()
                .contains("fake-credential")
        );
        assert!(
            fs::read_to_string(&secrets_path)
                .unwrap()
                .contains("fake-credential")
        );
        let account = pc.config().cloud_storage.account.unwrap();
        assert_eq!(account.credential.expose(), "fake-credential");

        run_disconnect(&pc.ctx).unwrap();

        assert!(pc.config().cloud_storage.account.is_none());
        assert!(!secrets_path.exists());
    }

    #[test]
    fn a_backup_is_recorded_and_not_made_twice() {
        let pc = Pc::connected();
        pc.snapshot("level 1");

        assert_eq!(pc.back_up().unwrap(), Exit::Success);
        assert_eq!(pc.back_up().unwrap(), Exit::Success);

        let stored = pc.storage.list().unwrap();
        assert_eq!(stored.len(), 1);
        let last = pc.config().cloud_storage.last_backup.unwrap();
        assert_eq!(last.name, stored[0].details.name);

        back_up(&pc.ctx, WhenUnchanged::BackUpAnyway, Output::Text).unwrap();
        assert_eq!(pc.storage.list().unwrap().len(), 2);
    }

    #[test]
    fn a_backup_without_an_account_or_without_snapshots_sends_nothing() {
        let refused = Pc::new().back_up().unwrap_err();
        assert_eq!(refused.exit_code(), 1);
        assert!(
            refused.to_string().contains("--storage-connect"),
            "{refused}"
        );

        let empty = Pc::connected();
        assert_eq!(empty.back_up().unwrap(), Exit::Success);
        assert!(empty.storage.list().unwrap().is_empty());
    }

    #[test]
    fn a_clean_up_that_fails_needs_attention_but_keeps_the_backup() {
        let pc = Pc::connected();
        note_in_settings(&pc.ctx, |settings| settings.keep = 1).unwrap();
        pc.snapshot("level 1");
        pc.back_up().unwrap();
        pc.snapshot("level 2");
        pc.storage.refuse_trash();

        assert_eq!(pc.back_up().unwrap(), Exit::NeedsAttention);

        assert_eq!(pc.storage.list().unwrap().len(), 2);
        let last = pc.config().cloud_storage.last_backup.unwrap();
        assert_eq!(last.name, pc.storage.list().unwrap()[0].details.name);
    }

    #[test]
    fn a_downloaded_backup_restores_the_history_on_a_pc_that_lost_everything() {
        let pc = Pc::connected();
        pc.snapshot("level 1");
        pc.snapshot("level 2");
        pc.back_up().unwrap();
        let file = pc.home.path().join("saves.bundle");
        let args = ["--storage-download", "latest", file.to_str().unwrap()];

        run_download(&pc.ctx, &args.map(str::to_string)).unwrap();

        let mut fresh = default_config();
        fresh.local_repo_path = pc.home.path().join("fresh/repo");
        fresh.provider_libraries.clear();
        crate::portability::reinstate_full_structure(
            &mut fresh,
            file.to_str(),
            &pc.home.path().join("restored"),
            crate::overwrite::RunningGames::Known(&Default::default()),
        )
        .unwrap();
        let save = fresh.local_repo_path.join("steam/hades/save.dat");
        assert_eq!(fs::read_to_string(save).unwrap(), "level 2");
        assert!(
            !crate::git_ops::has_origin_remote(&fresh.local_repo_path),
            "a backup file is not a place to sync with"
        );
    }

    #[test]
    fn an_unknown_provider_is_a_usage_error_that_names_the_known_ones() {
        let args = ["--storage-connect", "floppy"].map(str::to_string);

        let refused = run_connect(&Pc::new().ctx, &args).unwrap_err();

        assert_eq!(refused.exit_code(), 2);
        assert!(refused.to_string().contains("google-drive"), "{refused}");
    }

    #[test]
    fn diagnostics_name_the_account_and_never_the_credential() {
        let settings = Pc::connected().config().cloud_storage;

        let text = describe_settings(&settings);
        let json = describe_settings_as_json(&settings).to_string();

        for shown in [text, json] {
            assert!(shown.contains("player@example.com"), "{shown}");
            assert!(!shown.contains("fake-credential"), "{shown}");
        }
    }
}
