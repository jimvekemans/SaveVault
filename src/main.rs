use anyhow::{Context, Result, bail};
use save_game_manager::config::{default_config_path, load_config, save_config};
use save_game_manager::detect::db::{SaveDb, UpdateOutcome, default_db_dir, import_manifest_file, update_database};
use save_game_manager::detect::{AUTO_ENABLE_CONFIDENCE, merge_scan_results, scan_installed_games};
use save_game_manager::models::{AppConfig, Platform};
use save_game_manager::portability::reinstate_full_structure;
use save_game_manager::profiles::{ProfileStart, create_profile, profile_summaries, switch_profile};
use save_game_manager::providers::find_multi_provider_groups;
use save_game_manager::sync_engine::{
    SyncOptions, SyncOutcome, game_health, games_due_on_startup, list_snapshots, live_state,
    pull_cloud_catalog, repo_subpath_for_game, rollback_game_to_commit, sync_games,
};
use save_game_manager::watcher::{ProcessLister, probes_for, running_games};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// `--json`: print one JSON document on stdout instead of text (progress goes to stderr).
static JSON_OUTPUT: AtomicBool = AtomicBool::new(false);

fn json_output() -> bool {
    JSON_OUTPUT.load(Ordering::Relaxed)
}

/// Exit code for "it ran, but something needs you": a save conflict, a failed upload, or a
/// game that could not be saved. Scripts can tell this apart from success (0) and errors (1).
const EXIT_NEEDS_ATTENTION: i32 = 3;

fn print_json(value: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string()));
}

/// Commands that change the config or the repository take the same lock as the desktop app, so
/// a CLI run (cron, a launcher wrapper) can never work on the repository at the same time.
fn job_lock() -> Result<std::fs::File> {
    use save_game_manager::instance::{JOB, try_lock};
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut told = false;
    loop {
        if let Some(lock) = try_lock(JOB) {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            bail!("SaveVault is busy in another window or command. Try again when it has finished.");
        }
        if !told {
            eprintln!("Waiting for another SaveVault job to finish...");
            told = true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// True when the sync left something the user has to look at.
fn needs_attention(outcome: &SyncOutcome) -> bool {
    !outcome.conflicts.is_empty()
        || outcome.push_error.is_some()
        || outcome
            .skipped
            .iter()
            .any(|(_, why)| why.contains("could not be"))
}

fn print_help() {
    println!(
        "\
SaveVault {version} - game save backup, sync, profiles and rollback

USAGE:
    save_game_manager [OPTIONS]

Without options the desktop app opens.

GENERAL:
    -h, --help                        Show this help
    -V, --version                     Show the version
        --minimized                   Open the desktop app minimized (used for autostart)
        --status                      Show settings and every tracked game with its state

DETECTION:
        --scan                        Find installed games and their save locations, and track them
        --detect                      Same as --scan but only prints what it would do
        --protect <GAME_OR_PROVIDER>  Track matching scanned game(s) (e.g. 'retroarch' or 'elden')
        --launch <GAME>               Launch a RetroArch game directly with its KBM profile
        --print-udev-rule             Print the udev rule mouse look needs (install it once with sudo)
        --update-db                   Download / refresh the save location database now
        --import-db <manifest.yaml>   Build the save location database from a local manifest file

BACKUP & SYNC:
        --sync-all                    Snapshot (and cloud-sync) every tracked game, then exit
        --sync-startup                Run only the games scheduled for 'On Startup'
        --sync <GAME>                 Snapshot one game (id or part of its name)
        --pull                        Fetch the cloud catalog and list games saved on other PCs
        --reinstate [REPO_OR_PATH]    Rebuild games and saves from a repository after a reset

HISTORY SIZE:
        --compact-history <DAYS>      Fold snapshots older than DAYS into one starting snapshot
                                      (labelled snapshots are kept; a full copy is saved first)

MOVING FROM LUDUSAVI:
        --import-ludusavi <FOLDER>    List the games in a Ludusavi backup folder
        --import-ludusavi <FOLDER> <LUDUSAVI_GAME> [GAME]
                                      Lay that backup's newest saves over a tracked game's save
                                      folders (current files are zipped first, nothing is deleted)

AUTOMATION:
        --wrap <GAME> -- <command...> Bring the newest saves here, run the game, snapshot when it closes
                                      (Steam launch options: save_game_manager --wrap <GAME> -- %command%)
        --json                        With --status, --sync*, --history, --restore, --wrap: print JSON
                                      (progress goes to stderr). Exit code 3 = needs your attention
                                      (conflict, failed upload, or a game that could not be saved).

HISTORY & PROFILES:
        --history <GAME>              List a game's snapshots
        --restore <GAME> <SNAPSHOT> [--force]
                                      Restore a snapshot (a safety zip of current files is kept);
                                      refused while the game is running unless --force
        --profiles <GAME>             List a game's save profiles
        --new-profile <GAME> <NAME>   Create an empty profile (a fresh character / playthrough)
        --switch-profile <GAME> <PROFILE>
                                      Swap the live saves to another profile",
        version = env!("CARGO_PKG_VERSION")
    );
}

fn load() -> Result<(PathBuf, AppConfig)> {
    let path = default_config_path();
    let cfg = load_config(&path)?;
    Ok((path, cfg))
}

fn load_db() -> Option<SaveDb> {
    SaveDb::load_from_dir(&default_db_dir()).ok().flatten()
}

fn ensure_db(cfg: &AppConfig) -> Option<SaveDb> {
    if cfg.auto_update_detection_db
        && let Err(err) = update_database(&default_db_dir(), false)
    {
        eprintln!("Note: {err}");
    }
    let db = load_db();
    if db.is_none() {
        eprintln!("Note: save location database not available; using Steam Cloud folders and smart scan only.");
    }
    db
}

/// Resolves a user-supplied game reference (exact id, or a unique part of the name / id).
fn find_game_id(cfg: &AppConfig, needle: &str) -> Result<String> {
    if let Some(g) = cfg.games.iter().find(|g| g.id == needle) {
        return Ok(g.id.clone());
    }
    // Compare on slugs so symbols and capitalisation ("DARK SOULS™ III") do not matter.
    let wanted = save_game_manager::providers::slugify_game_name(needle);
    let hits: Vec<&save_game_manager::models::GameEntry> = cfg
        .games
        .iter()
        .filter(|g| {
            g.game_slug.contains(&wanted)
                || save_game_manager::providers::slugify_game_name(&g.name).contains(&wanted)
        })
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => bail!("No tracked game matches '{needle}'. Run --status to list games."),
        many => bail!(
            "'{needle}' matches several games: {}",
            many.iter().map(|g| g.id.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn print_status() -> Result<()> {
    let (config_path, cfg) = load()?;
    if json_output() {
        let running = running_games(&probes_for(&cfg.games), &ProcessLister::new().cmdlines());
        let games: Vec<serde_json::Value> = cfg
            .games
            .iter()
            .map(|g| {
                let live = (!g.is_placeholder()).then(|| live_state(&cfg, g));
                serde_json::json!({
                    "id": g.id,
                    "name": g.name,
                    "provider": g.provider.slug(),
                    "enabled": g.enabled,
                    "located": !g.is_placeholder(),
                    "running": running.contains(&g.id),
                    "state": game_health(g, running.contains(&g.id), live.as_ref()).label(),
                    "files": live.as_ref().map(|l| l.files).unwrap_or(0),
                    "save_dir": g.save_dir,
                    "active_profile": g.active_profile,
                    "conflict": g.sync_state.conflict.is_some(),
                    "last_synced_at": g.last_synced_at,
                    "last_sync_status": g.last_sync_status,
                })
            })
            .collect();
        print_json(&serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "machine": cfg.machine_name,
            "config": config_path,
            "repository": cfg.local_repo_path,
            "sync_enabled": cfg.sync_enabled,
            "shared_save_folders": save_game_manager::sync_engine::shared_save_folders(&cfg),
            "games": games,
        }));
        return Ok(());
    }
    println!("SaveVault {} on {}", env!("CARGO_PKG_VERSION"), Platform::current().display_name());
    println!("This PC: {}", cfg.machine_name);
    println!("Config: {}", config_path.display());
    println!("Local repository: {}", cfg.local_repo_path.display());
    let cloud = match (cfg.custom_remote(), cfg.auth.has_remote_credentials()) {
        (Some(url), _) => format!("custom remote {url}"),
        (None, true) => format!("GitHub {}/{}", cfg.auth.github_username(), cfg.repo_name),
        (None, false) => "not connected (snapshots stay on this PC)".to_string(),
    };
    println!("Cloud: {cloud} | automatic sync: {}", if cfg.sync_enabled { "on" } else { "off" });
    println!("Schedule: {}", cfg.global_sync_rate.display_label());
    println!(
        "Snapshot when a game closes: {} | safety backups: {} (keep {})",
        cfg.backup_on_game_exit, cfg.safety_backups, cfg.safety_backup_keep
    );
    match load_db() {
        Some(db) => println!(
            "Save location database: {} games{}",
            db.len(),
            db.meta
                .fetched_at
                .map(|t| format!(", fetched {}", t.format("%Y-%m-%d")))
                .unwrap_or_default()
        ),
        None => println!("Save location database: not downloaded yet (run --update-db)"),
    }

    println!("\nLaunchers:");
    for lib in &cfg.provider_libraries {
        let found = lib.library_paths.iter().filter(|p| p.exists()).count();
        println!(
            "  {:<12} {} ({found}/{} folders found)",
            lib.provider.display_name(),
            if lib.enabled { "on " } else { "off" },
            lib.library_paths.len()
        );
    }

    let probes = probes_for(&cfg.games);
    let running = running_games(&probes, &ProcessLister::new().cmdlines());

    println!("\nGames ({}):", cfg.games.len());
    for g in &cfg.games {
        let live = (!g.is_placeholder()).then(|| live_state(&cfg, g));
        let health = game_health(g, running.contains(&g.id), live.as_ref());
        let profile = if g.profiles.is_empty() {
            String::new()
        } else {
            format!(" | profile: {}", g.profile_name(&g.active_profile))
        };
        println!(
            "  [{:<10}] {:<44} {:<20} {} file(s){profile}",
            g.provider.display_name(),
            g.name,
            health.label(),
            live.as_ref().map(|l| l.files).unwrap_or(0),
        );
        println!(
            "      saves: {}",
            if g.is_placeholder() { "(not located on this PC)".to_string() } else { g.save_dir.display().to_string() }
        );
        if let Some(d) = &g.detection {
            println!("      found by: {} ({}%) - {}", d.source.display_name(), d.confidence, d.reason);
        }
        println!(
            "      repository folder: {}",
            repo_subpath_for_game(g, cfg.separate_folder_per_provider).display()
        );
    }
    let shared = save_game_manager::sync_engine::shared_save_folders(&cfg);
    if !shared.is_empty() {
        println!("\nWARNING: these folders are tracked as a whole by more than one game;");
        println!("restoring one of the games would roll the others back too. Limit each game to its own files:");
        for s in &shared {
            println!("  - {}: {}", s.folder.display(), s.games.join(", "));
        }
    }
    let multi = find_multi_provider_groups(&cfg.games);
    if !multi.is_empty() {
        println!("\nOwned on several stores:");
        for (slug, providers) in multi {
            let names: Vec<&str> = providers.iter().map(|p| p.display_name()).collect();
            println!("  - {}: {}", slug, names.join(", "));
        }
    }
    Ok(())
}

fn run_scan(dry_run: bool) -> Result<()> {
    let (config_path, mut cfg) = load()?;
    let db = ensure_db(&cfg);
    let scanned = scan_installed_games(&cfg.provider_libraries, db.as_ref(), cfg.include_config_roots);

    println!("Installed games found: {}\n", scanned.len());
    for (g, det) in &scanned {
        let mark = if det.info.confidence >= AUTO_ENABLE_CONFIDENCE { "ok " } else { " ? " };
        println!(
            "[{mark}] [{:<10}] {:<44} {:>3}%  {}",
            g.provider.display_name(),
            g.name,
            det.info.confidence,
            det.info.source.display_name()
        );
        for (i, root) in det.saves.iter().enumerate() {
            let include = if root.include.is_empty() { String::new() } else { format!("  [{}]", root.include.join(", ")) };
            println!(
                "        {} {}{include}  ({} file(s), {:.1} MB)",
                if i == 0 { "saves:" } else { "  also:" },
                root.path.display(),
                root.stats.files,
                root.stats.bytes as f64 / 1_048_576.0
            );
        }
        for root in &det.configs {
            println!("        settings: {} ({} file(s))", root.path.display(), root.stats.files);
        }
        for m in &det.mod_sources {
            println!("        mods: {} ({})", m.path.display(), m.label);
        }
        if det.saves.is_empty() {
            println!("        {}", det.info.reason);
        }
    }

    let summary = merge_scan_results(&mut cfg, scanned);
    println!(
        "\n{} new game(s), {} located, {} with a better location available, {} need a look.",
        summary.added.len(),
        summary.located.len(),
        summary.suggestions.len(),
        summary.needs_review.len()
    );
    for (id, det) in &summary.suggestions {
        if let (Some(g), Some(root)) = (cfg.games.iter().find(|g| &g.id == id), det.saves.first()) {
            println!("  suggestion for {}:\n      now:    {}\n      better: {}", g.name, g.save_dir.display(), root.path.display());
        }
    }
    if dry_run {
        println!("\nDry run: nothing was changed.");
    } else {
        save_config(&config_path, &cfg)?;
        println!("\nSaved. {} game(s) tracked.", cfg.games.len());
    }
    Ok(())
}

fn print_outcome(outcome: &SyncOutcome, cfg: &AppConfig) {
    if json_output() {
        print_json(&serde_json::json!({
            "needs_attention": needs_attention(outcome),
            "outcome": outcome,
        }));
        return;
    }
    let name = |id: &String| {
        cfg.games
            .iter()
            .find(|g| &g.id == id)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| id.clone())
    };
    println!(
        "Saved: {} | restored from cloud: {} | unchanged: {} | need your choice: {} | skipped: {}",
        outcome.uploaded.len(),
        outcome.downloaded.len(),
        outcome.unchanged.len(),
        outcome.conflicts.len(),
        outcome.skipped.len()
    );
    for id in &outcome.uploaded {
        println!("  saved      {}", name(id));
    }
    for id in &outcome.downloaded {
        println!("  restored   {}", name(id));
    }
    for id in &outcome.conflicts {
        println!("  CONFLICT   {} (open SaveVault to choose which saves to keep)", name(id));
    }
    for (id, why) in &outcome.skipped {
        println!("  skipped    {} ({why})", name(id));
    }
    for id in &outcome.adopted_from_cloud {
        println!("  new from cloud: {}", name(id));
    }
    for w in &outcome.warnings {
        println!("WARNING: {}", w.message);
    }
    match (&outcome.committed_sha, outcome.pushed_to_remote, &outcome.push_error) {
        (_, _, Some(err)) => println!("Cloud: {err}"),
        (_, true, None) => println!("Cloud copy is up to date."),
        (Some(_), false, None) => println!("Snapshot kept on this PC."),
        (None, false, None) => {}
    }
}

fn run_sync(ids_for: impl Fn(&AppConfig) -> Result<Vec<String>>) -> Result<()> {
    let _lock = job_lock()?;
    let (config_path, mut cfg) = load()?;
    let ids = ids_for(&cfg)?;
    if ids.is_empty() {
        if json_output() {
            print_json(&serde_json::json!({ "needs_attention": false, "outcome": SyncOutcome::default() }));
        } else {
            println!("No games due for sync.");
        }
        return Ok(());
    }
    let running = running_games(&probes_for(&cfg.games), &ProcessLister::new().cmdlines());
    let progress = |_level, msg: &str| {
        if json_output() {
            eprintln!("{msg}");
        } else {
            println!("{msg}");
        }
    };
    let use_remote = cfg.sync_enabled;
    let result = sync_games(
        &mut cfg,
        &ids,
        SyncOptions {
            use_remote,
            progress: Some(&progress),
            running,
            ..Default::default()
        },
    );
    // State changed by the pass is kept even when a later step failed.
    save_config(&config_path, &cfg)?;
    let outcome = result?;
    print_outcome(&outcome, &cfg);
    if needs_attention(&outcome) {
        std::process::exit(EXIT_NEEDS_ATTENTION);
    }
    Ok(())
}

/// `--import-ludusavi <FOLDER>` lists the games in a Ludusavi backup folder and which tracked
/// game each would go to. `--import-ludusavi <FOLDER> <LUDUSAVI_GAME> [GAME]` imports one.
fn run_import_ludusavi(args: &[String]) -> Result<()> {
    use save_game_manager::detect::db::title_key_variants;
    use save_game_manager::ludusavi_import::{import_into_game, list_games, plan_import};

    let folder = PathBuf::from(arg(args, 1, "Ludusavi backup folder")?);
    let found = list_games(&folder)?;
    let (config_path, mut cfg) = load()?;
    // A tracked game "matches" when one of its title keys equals one of the backup's.
    let tracked_for = |name: &str| -> Option<String> {
        let wanted = title_key_variants(name);
        cfg.games
            .iter()
            .find(|g| title_key_variants(&g.name).iter().any(|k| wanted.contains(k)))
            .map(|g| g.id.clone())
    };

    let Some(which) = args.get(2) else {
        if json_output() {
            let rows: Vec<serde_json::Value> = found
                .iter()
                .map(|g| serde_json::json!({ "backup": g, "tracked_game": tracked_for(&g.name) }))
                .collect();
            print_json(&serde_json::json!({ "games": rows }));
            return Ok(());
        }
        if found.is_empty() {
            println!("No Ludusavi backups found in {} (looked for folders with a mapping.yaml).", folder.display());
            return Ok(());
        }
        println!("{} game(s) in {}:", found.len(), folder.display());
        for g in &found {
            let target = match tracked_for(&g.name) {
                Some(id) => format!("-> {id}"),
                None => "(no tracked game with this name)".to_string(),
            };
            println!(
                "  {:<40} {:>4} file(s) {:>10}  {}  {target}",
                g.name,
                g.files,
                format!("{} KB", g.bytes.div_ceil(1024)),
                g.latest.map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default(),
            );
        }
        println!("\nImport one with: --import-ludusavi <FOLDER> <LUDUSAVI_GAME> [GAME]");
        return Ok(());
    };

    let wanted = which.to_lowercase();
    let source = found
        .iter()
        .find(|g| g.name.to_lowercase() == wanted)
        .or_else(|| found.iter().find(|g| g.name.to_lowercase().contains(&wanted)))
        .with_context(|| format!("No Ludusavi backup named '{which}' in {}", folder.display()))?;
    let id = match args.get(3).filter(|a| !a.starts_with("--")) {
        Some(needle) => find_game_id(&cfg, needle)?,
        None => tracked_for(&source.name).with_context(|| {
            format!("No tracked game is called '{}'. Name the target game as a third argument.", source.name)
        })?,
    };
    let running = running_games(&probes_for(&cfg.games), &ProcessLister::new().cmdlines());
    if running.contains(&id) {
        bail!("That game is running. Close it first, or it will overwrite the imported saves.");
    }
    let target = cfg.games.iter().find(|g| g.id == id).context("game vanished")?;
    let plan = plan_import(&source.dir, target)?;
    if !json_output() {
        println!(
            "Importing \"{}\" into {}: {} file(s) fit, {} do not.",
            source.name,
            target.name,
            plan.matched.len(),
            plan.unmatched.len()
        );
        for path in plan.unmatched.iter().take(20) {
            println!("  left out  {path}");
        }
    }
    let outcome = import_into_game(&cfg, &source.dir, &id)?;
    // Record the imported state as a snapshot so it shows up in the timeline.
    let use_remote = cfg.sync_enabled;
    let sync = sync_games(
        &mut cfg,
        std::slice::from_ref(&id),
        SyncOptions {
            use_remote,
            label: Some("Imported from Ludusavi"),
            ..Default::default()
        },
    );
    save_config(&config_path, &cfg)?;
    if json_output() {
        print_json(&serde_json::json!({ "import": outcome, "snapshot": sync.as_ref().ok() }));
    } else {
        println!(
            "Imported {} file(s).{}",
            outcome.restored,
            match &outcome.safety_backup {
                Some(zip) => format!(" The files that were there before are in {}.", zip.display()),
                None => String::new(),
            }
        );
    }
    sync?;
    Ok(())
}

/// Polls until `game_id` is no longer running (two misses in a row), for launchers that start
/// the game and return at once. Gives up waiting for it to appear after `appear`.
fn wait_for_game_exit(cfg: &AppConfig, game_id: &str, appear: Duration) {
    let probes = probes_for(&cfg.games);
    let mut lister = ProcessLister::new();
    let started = Instant::now();
    let mut seen = false;
    let mut misses = 0u8;
    loop {
        let running = running_games(&probes, &lister.cmdlines()).contains(game_id);
        if running {
            seen = true;
            misses = 0;
        } else {
            misses += 1;
            if (seen && misses >= 2) || (!seen && started.elapsed() >= appear) {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// `--wrap <GAME> -- <command...>`: bring the newest saves here, run the game, snapshot after.
///
/// Meant for a launcher's "launch options" (Steam: `save_game_manager --wrap <GAME> --
/// %command%`), so saves are current before play and protected after, without the desktop app
/// running. Nothing here may stop the game from starting: sync problems are reported and the
/// game is launched anyway.
fn run_wrap(args: &[String]) -> Result<i32> {
    let split = args
        .iter()
        .position(|a| a == "--")
        .context("Usage: --wrap <GAME> -- <command> [args...]")?;
    let needle = args.get(1).filter(|_| split == 2).context("Usage: --wrap <GAME> -- <command> [args...]")?;
    let command = &args[split + 1..];
    if command.is_empty() {
        bail!("Usage: --wrap <GAME> -- <command> [args...]");
    }

    let sync_one = |phase: &str, skip_running_check: bool| -> Option<(AppConfig, String, SyncOutcome)> {
        let lock = job_lock().map_err(|e| eprintln!("SaveVault ({phase}): {e:#}")).ok()?;
        let (config_path, mut cfg) = load().map_err(|e| eprintln!("SaveVault ({phase}): {e:#}")).ok()?;
        let id = find_game_id(&cfg, needle)
            .map_err(|e| eprintln!("SaveVault ({phase}): {e:#}"))
            .ok()?;
        let running = if skip_running_check {
            Default::default()
        } else {
            running_games(&probes_for(&cfg.games), &ProcessLister::new().cmdlines())
        };
        let progress = |_level, msg: &str| eprintln!("SaveVault: {msg}");
        let use_remote = cfg.sync_enabled;
        let result = sync_games(
            &mut cfg,
            std::slice::from_ref(&id),
            SyncOptions {
                use_remote,
                progress: Some(&progress),
                running,
                ..Default::default()
            },
        );
        let _ = save_config(&config_path, &cfg);
        drop(lock);
        match result {
            Ok(outcome) => Some((cfg, id, outcome)),
            Err(e) => {
                eprintln!("SaveVault ({phase}): {e:#}");
                None
            }
        }
    };

    let before = sync_one("before launch", false);
    if let Some((_, _, outcome)) = &before
        && !outcome.conflicts.is_empty()
    {
        eprintln!(
            "SaveVault: this PC and the cloud both have new saves for this game. Nothing was overwritten; open SaveVault to choose."
        );
    }

    let status = std::process::Command::new(&command[0])
        .args(&command[1..])
        .status()
        .with_context(|| format!("Failed to start '{}'", command[0]))?;
    // Some launchers hand over to the real game and return at once; wait for the game itself.
    if let Some((cfg, id, _)) = &before {
        wait_for_game_exit(cfg, id, Duration::from_secs(20));
    }

    let after = sync_one("after play", true);
    let attention = [&before, &after]
        .into_iter()
        .flatten()
        .any(|(_, _, outcome)| needs_attention(outcome));
    if json_output() {
        print_json(&serde_json::json!({
            "game_exit_code": status.code(),
            "needs_attention": attention,
            "before": before.as_ref().map(|(_, _, o)| o),
            "after": after.as_ref().map(|(_, _, o)| o),
        }));
    }
    Ok(match status.code() {
        Some(0) | None if attention => EXIT_NEEDS_ATTENTION,
        Some(code) => code,
        None => 1,
    })
}

fn run_reinstate(source: Option<&str>) -> Result<()> {
    let (config_path, mut cfg) = load()?;
    let fallback = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("save_game_manager")
        .join("restored_saves");
    let outcome = reinstate_full_structure(&mut cfg, source, &fallback)?;
    save_config(&config_path, &cfg)?;
    println!(
        "Re-instated {} game(s), restored {} file(s), and imported {} save state label(s).",
        outcome.games_reinstated, outcome.files_restored, outcome.labels_restored
    );
    Ok(())
}

fn arg<'a>(args: &'a [String], idx: usize, what: &str) -> Result<&'a str> {
    args.get(idx)
        .map(String::as_str)
        .with_context(|| format!("Missing {what}. See --help."))
}

fn run_cli(args: &[String]) -> Result<bool> {
    let Some(flag) = args.first().map(String::as_str) else {
        return Ok(false);
    };
    // Held for the whole command by everything that writes the config or the repository.
    // (`--sync*` and `--wrap` take it themselves, the latter only around its two syncs.)
    let _lock = match flag {
        "--scan" | "--protect" | "--restore" | "--new-profile" | "--switch-profile" | "--reinstate"
        | "--pull" | "--import-ludusavi" | "--compact-history" => Some(job_lock()?),
        _ => None,
    };
    match flag {
        "--wrap" => std::process::exit(run_wrap(args)?),
        "--import-ludusavi" => run_import_ludusavi(args)?,
        "--compact-history" => {
            let days: u32 = arg(args, 1, "number of days to keep")?
                .parse()
                .context("--compact-history needs a whole number of days, for example 90")?;
            let (config_path, mut cfg) = load()?;
            let use_remote = cfg.sync_enabled;
            let result = save_game_manager::sync_engine::compact_snapshot_history(&mut cfg, days, use_remote);
            save_config(&config_path, &cfg)?;
            let summary = result?;
            if json_output() {
                print_json(&serde_json::json!({ "compacted": summary }));
            } else {
                match &summary {
                    None => println!("Nothing to compact: no unlabelled snapshots are older than {days} days."),
                    Some(s) => {
                        println!(
                            "Folded {} old snapshot(s); {} remain. Repository: {} KB -> {} KB.",
                            s.removed_snapshots,
                            s.kept_snapshots,
                            s.repository_bytes_before / 1024,
                            s.repository_bytes_after / 1024
                        );
                        println!("A full copy of the old history is in {}", s.backup_file.display());
                        println!("(restore it with `git clone <that file>`; delete it to free the space).");
                        match (s.uploaded, &s.upload_error) {
                            (Some(true), _) => println!("The cloud copy was replaced. Other PCs follow on their next sync."),
                            (Some(false), Some(err)) => println!("Uploading failed and will be retried on the next sync: {err}"),
                            _ => {}
                        }
                    }
                }
            }
            if summary.is_some_and(|s| s.uploaded == Some(false)) {
                std::process::exit(EXIT_NEEDS_ATTENTION);
            }
        }
        "-h" | "--help" => print_help(),
        "-V" | "--version" => println!("SaveVault {}", env!("CARGO_PKG_VERSION")),
        "--minimized" => return Ok(false),
        "--print-udev-rule" => print!("{}", save_game_manager::kbm::UDEV_RULE),
        "--status" => print_status()?,
        "--scan" => run_scan(false)?,
        "--detect" => run_scan(true)?,
        "--protect" => {
            let needle = arg(args, 1, "game or provider")?.to_lowercase();
            let (config_path, mut cfg) = load()?;
            let db = load_db();
            let scanned = scan_installed_games(&cfg.provider_libraries, db.as_ref(), cfg.include_config_roots);
            let mut added = Vec::new();
            for (g, _) in scanned {
                let matches = g.id.to_lowercase().contains(&needle)
                    || g.name.to_lowercase().contains(&needle)
                    || g.provider.slug() == needle;
                if matches && !cfg.games.iter().any(|e| e.id == g.id) {
                    cfg.ignored_game_ids.retain(|id| id != &g.id);
                    added.push(g.id.clone());
                    cfg.games.push(g);
                }
            }
            save_config(&config_path, &cfg)?;
            println!("Protected {} matching game(s): {}", added.len(), added.join(", "));
        }
        "--launch" => {
            let needle = arg(args, 1, "game")?;
            let (config_path, cfg) = load()?;
            let id = find_game_id(&cfg, needle)?;
            let game = cfg.games.iter().find(|g| g.id == id).context("game vanished")?;
            let pid = save_game_manager::retroarch::launch_retroarch_game(&config_path, &cfg, game, false)?;
            println!("Launched {} in RetroArch (PID {pid}).", game.name);
        }
        "--update-db" => match update_database(&default_db_dir(), true)? {
            UpdateOutcome::Updated { games } => println!("Save location database updated: {games} games."),
            UpdateOutcome::NotModified | UpdateOutcome::Fresh => println!("Save location database is already current."),
        },
        "--import-db" => {
            let n = import_manifest_file(Path::new(arg(args, 1, "manifest file")?), &default_db_dir())?;
            println!("Save location database built from file: {n} games.");
        }
        "--sync-startup" => run_sync(|cfg| {
            if !cfg.sync_enabled {
                println!("Automatic sync is off. Turn it on in Settings first.");
                return Ok(Vec::new());
            }
            Ok(games_due_on_startup(cfg))
        })?,
        "--sync-all" => run_sync(|cfg| Ok(cfg.games.iter().filter(|g| g.enabled).map(|g| g.id.clone()).collect()))?,
        "--sync" => {
            let needle = arg(args, 1, "game")?.to_string();
            run_sync(move |cfg| Ok(vec![find_game_id(cfg, &needle)?]))?
        }
        "--pull" => {
            let (config_path, mut cfg) = load()?;
            let added = pull_cloud_catalog(&mut cfg)?;
            save_config(&config_path, &cfg)?;
            println!("{} game(s) found in the cloud that are not set up on this PC:", added.len());
            for id in added {
                println!("  {id}");
            }
            println!("Run --scan after installing them to restore their saves.");
        }
        "--reinstate" => run_reinstate(args.get(1).map(String::as_str))?,
        "--history" => {
            let (_, cfg) = load()?;
            let id = find_game_id(&cfg, arg(args, 1, "game")?)?;
            let game = cfg.games.iter().find(|g| g.id == id).context("game vanished")?;
            if json_output() {
                print_json(&serde_json::json!({
                    "game": game.id,
                    "profile": game.active_profile,
                    "snapshots": list_snapshots(&cfg, &id, &game.active_profile, 100)?,
                }));
                return Ok(true);
            }
            println!("{} - profile \"{}\"", game.name, game.profile_name(&game.active_profile));
            for c in list_snapshots(&cfg, &id, &game.active_profile, 100)? {
                println!(
                    "  {}  {}  {:<10} {}{}",
                    c.short_hash,
                    c.timestamp,
                    c.machine.as_deref().unwrap_or("-"),
                    c.message,
                    c.label.map(|l| format!("  [{l}]")).unwrap_or_default()
                );
            }
        }
        "--restore" => {
            let (config_path, mut cfg) = load()?;
            let id = find_game_id(&cfg, arg(args, 1, "game")?)?;
            let snapshot = arg(args, 2, "snapshot id")?.to_string();
            let force = args.iter().any(|a| a == "--force");
            let running = running_games(&probes_for(&cfg.games), &ProcessLister::new().cmdlines());
            if running.contains(&id) && !force {
                bail!("That game is running. Close it first (the game would overwrite the restored saves), or pass --force.");
            }
            let preview = save_game_manager::sync_engine::preview_restore(&cfg, &id, &snapshot)?;
            if !json_output() {
                println!(
                    "Restoring: {} file(s) replaced, {} brought back, {} removed.",
                    preview.will_replace.len(),
                    preview.will_add.len(),
                    preview.will_remove.len()
                );
                for f in preview.will_remove.iter().take(20) {
                    println!("  removes  {f}");
                }
            }
            let use_remote = cfg.sync_enabled;
            let n = rollback_game_to_commit(&mut cfg, &id, &snapshot, use_remote);
            save_config(&config_path, &cfg)?;
            let n = n?;
            if json_output() {
                print_json(&serde_json::json!({
                    "restored_files": n,
                    "replaced": preview.will_replace,
                    "added": preview.will_add,
                    "removed": preview.will_remove,
                }));
            } else {
                println!("Restored {n} file(s). The previous files are in the safety backups folder.");
            }
        }
        "--profiles" => {
            let (_, cfg) = load()?;
            let id = find_game_id(&cfg, arg(args, 1, "game")?)?;
            for p in profile_summaries(&cfg, &id) {
                println!(
                    "  {} {:<24} id: {:<16} last snapshot: {}",
                    if p.active { "*" } else { " " },
                    p.name,
                    if p.id.is_empty() { "(main)" } else { &p.id },
                    p.last_snapshot.map(|c| c.timestamp).unwrap_or_else(|| "never".to_string())
                );
            }
        }
        "--new-profile" => {
            let (config_path, mut cfg) = load()?;
            let id = find_game_id(&cfg, arg(args, 1, "game")?)?;
            let name = arg(args, 2, "profile name")?.to_string();
            let pid = create_profile(&mut cfg, &id, &name, "", ProfileStart::Empty);
            save_config(&config_path, &cfg)?;
            println!("Created profile \"{name}\" (id: {}). Use --switch-profile to start using it.", pid?);
        }
        "--switch-profile" => {
            let (config_path, mut cfg) = load()?;
            let id = find_game_id(&cfg, arg(args, 1, "game")?)?;
            let wanted = arg(args, 2, "profile")?.to_string();
            let game = cfg.games.iter().find(|g| g.id == id).context("game vanished")?;
            let pid = game
                .profile_ids()
                .into_iter()
                .find(|p| {
                    p == &wanted
                        || game.profile_name(p).eq_ignore_ascii_case(&wanted)
                        || (p.is_empty() && wanted.eq_ignore_ascii_case("main"))
                })
                .with_context(|| format!("No profile '{wanted}'. See --profiles."))?;
            if running_games(&probes_for(&cfg.games), &ProcessLister::new().cmdlines()).contains(&id) {
                bail!("Close the game before switching profiles.");
            }
            let use_remote = cfg.sync_enabled;
            let n = switch_profile(&mut cfg, &id, &pid, use_remote);
            save_config(&config_path, &cfg)?;
            println!("Switched; {} file(s) put in place.", n?);
        }
        other => {
            eprintln!("Unknown option: {other}\n");
            print_help();
            std::process::exit(2);
        }
    }
    Ok(true)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        // `savevault --status | head` closes the pipe early; that is not an error worth a panic.
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if info.to_string().contains("Broken pipe") {
                std::process::exit(0);
            }
            default_hook(info);
        }));
    }
    let mut args = args;
    if let Some(pos) = args.iter().position(|a| a == "--json")
        && args.iter().position(|a| a == "--").is_none_or(|sep| pos < sep)
    {
        args.remove(pos);
        JSON_OUTPUT.store(true, Ordering::Relaxed);
    }
    if run_cli(&args)? {
        return Ok(());
    }
    let minimized = args.first().map(String::as_str) == Some("--minimized");
    save_game_manager::app::run(minimized)
}
