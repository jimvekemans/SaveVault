//! Finding games: `--scan`, `--detect`, `--protect`, `--launch`, `--update-db`, `--import-db`.

use super::{Exit, arg, ensure_db, find_game_id, load, load_db};
use crate::config::save_config;
use crate::detect::db::{Refresh, UpdateOutcome, default_db_dir, import_manifest_file, update_database};
use crate::detect::{AUTO_ENABLE_CONFIDENCE, Detection, ScanSummary, merge_scan_results, scan_installed_games};
use crate::models::{AppConfig, GameEntry};
use crate::retroarch::{BridgeLifetime, launch_retroarch_game};
use anyhow::{Context, Result};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunMode {
    Apply,
    /// Print what would change; write nothing.
    Preview,
}

pub(super) fn run_scan(mode: RunMode) -> Result<Exit> {
    let (config_path, mut config) = load()?;
    let db = ensure_db(&config);
    let scanned = scan_installed_games(&config.provider_libraries, db.as_ref(), config.config_roots());
    print_scanned_games(&scanned);

    let summary = merge_scan_results(&mut config, scanned);
    print_scan_summary(&config, &summary);
    match mode {
        RunMode::Preview => println!("\nDry run: nothing was changed."),
        RunMode::Apply => {
            save_config(&config_path, &config)?;
            println!("\nSaved. {} game(s) tracked.", config.games.len());
        }
    }
    Ok(Exit::Success)
}

fn print_scanned_games(scanned: &[(GameEntry, Detection)]) {
    println!("Installed games found: {}\n", scanned.len());
    for (game, detection) in scanned {
        let mark = if detection.info.confidence >= AUTO_ENABLE_CONFIDENCE { "ok " } else { " ? " };
        println!(
            "[{mark}] [{:<10}] {:<44} {:>3}%  {}",
            game.provider.display_name(),
            game.name,
            detection.info.confidence,
            detection.info.source.display_name()
        );
        print_detected_locations(detection);
    }
}

fn print_detected_locations(detection: &Detection) {
    for (i, root) in detection.saves.iter().enumerate() {
        let include = if root.include.is_empty() {
            String::new()
        } else {
            format!("  [{}]", root.include.join(", "))
        };
        println!(
            "        {} {}{include}  ({} file(s), {:.1} MB)",
            if i == 0 { "saves:" } else { "  also:" },
            root.path.display(),
            root.stats.files,
            root.stats.bytes as f64 / 1_048_576.0
        );
    }
    for root in &detection.configs {
        println!("        settings: {} ({} file(s))", root.path.display(), root.stats.files);
    }
    for source in &detection.mod_sources {
        println!("        mods: {} ({})", source.path.display(), source.label);
    }
    if detection.saves.is_empty() {
        println!("        {}", detection.info.reason);
    }
}

fn print_scan_summary(config: &AppConfig, summary: &ScanSummary) {
    println!(
        "\n{} new game(s), {} located, {} with a better location available, {} need a look.",
        summary.added.len(),
        summary.located.len(),
        summary.suggestions.len(),
        summary.needs_review.len()
    );
    for (id, detection) in &summary.suggestions {
        let game = config.games.iter().find(|g| g.id == id);
        if let (Some(game), Some(root)) = (game, detection.saves.first()) {
            println!(
                "  suggestion for {}:\n      now:    {}\n      better: {}",
                game.name,
                game.save_dir.display(),
                root.path.display()
            );
        }
    }
}

pub(super) fn run_protect(args: &[String]) -> Result<Exit> {
    let needle = arg(args, 1, "game or provider")?.to_lowercase();
    let (config_path, mut config) = load()?;
    let db = load_db();
    let scanned = scan_installed_games(&config.provider_libraries, db.as_ref(), config.config_roots());
    let mut added = Vec::new();
    for (game, _) in scanned {
        let matches = game.id.as_str().to_lowercase().contains(&needle)
            || game.name.to_lowercase().contains(&needle)
            || game.provider.slug() == needle;
        let already_tracked = config.games.iter().any(|tracked| tracked.id == game.id);
        if matches && !already_tracked {
            config.ignored_game_ids.retain(|id| id != &game.id);
            added.push(game.id.clone());
            config.games.push(game);
        }
    }
    save_config(&config_path, &config)?;
    println!("Protected {} matching game(s): {}", added.len(), added.join(", "));
    Ok(Exit::Success)
}

pub(super) fn run_launch(args: &[String]) -> Result<Exit> {
    let needle = arg(args, 1, "game")?;
    let (config_path, config) = load()?;
    let id = find_game_id(&config, needle)?;
    let game = config.games.iter().find(|g| g.id == id).context("game vanished")?;
    let pid = launch_retroarch_game(&config_path, &config, game, BridgeLifetime::EndsWithRetroArch)?;
    println!("Launched {} in RetroArch (PID {pid}).", game.name);
    Ok(Exit::Success)
}

pub(super) fn run_update_db() -> Result<Exit> {
    match update_database(&default_db_dir(), Refresh::Now)? {
        UpdateOutcome::Updated { games } => println!("Save location database updated: {games} games."),
        UpdateOutcome::NotModified | UpdateOutcome::Fresh => {
            println!("Save location database is already current.")
        }
    }
    Ok(Exit::Success)
}

pub(super) fn run_import_db(args: &[String]) -> Result<Exit> {
    let manifest = Path::new(arg(args, 1, "manifest file")?);
    let games = import_manifest_file(manifest, &default_db_dir())?;
    println!("Save location database built from file: {games} games.");
    Ok(Exit::Success)
}
