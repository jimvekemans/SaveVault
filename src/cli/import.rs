//! Bringing saves in: `--import-ludusavi`, `--reinstate`.

use super::{Exit, Output, arg, find_game_id, load, print_json, running_game_ids};
use crate::config::save_config;
use crate::detect::db::title_key_variants;
use crate::ludusavi_import::{LudusaviGame, import_into_game, list_games, plan_import};
use crate::models::{AppConfig, GameId};
use crate::portability::reinstate_full_structure;
use crate::sync_engine::{SyncOptions, sync_games};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// The tracked game a Ludusavi backup belongs to: one whose title keys overlap the backup's.
fn tracked_game_for(config: &AppConfig, backup_name: &str) -> Option<GameId> {
    let wanted = title_key_variants(backup_name);
    config
        .games
        .iter()
        .find(|g| title_key_variants(&g.name).iter().any(|key| wanted.contains(key)))
        .map(|g| g.id.clone())
}

/// `--import-ludusavi <FOLDER>` lists the games in a Ludusavi backup folder and which tracked
/// game each would go to. `--import-ludusavi <FOLDER> <LUDUSAVI_GAME> [GAME]` imports one.
pub(super) fn run_import_ludusavi(args: &[String], output: Output) -> Result<Exit> {
    let folder = PathBuf::from(arg(args, 1, "Ludusavi backup folder")?);
    let backups = list_games(&folder)?;
    match args.get(2) {
        None => print_ludusavi_backups(&folder, &backups, output)?,
        Some(backup_name) => import_ludusavi_backup(args, &folder, &backups, backup_name, output)?,
    }
    Ok(Exit::Success)
}

fn print_ludusavi_backups(folder: &Path, backups: &[LudusaviGame], output: Output) -> Result<()> {
    let (_, config) = load()?;
    if output == Output::Json {
        let rows: Vec<serde_json::Value> = backups
            .iter()
            .map(|b| serde_json::json!({ "backup": b, "tracked_game": tracked_game_for(&config, &b.name) }))
            .collect();
        return print_json(&serde_json::json!({ "games": rows }));
    }
    if backups.is_empty() {
        println!("No Ludusavi backups found in {} (looked for folders with a mapping.yaml).", folder.display());
        return Ok(());
    }
    println!("{} game(s) in {}:", backups.len(), folder.display());
    for backup in backups {
        let target = match tracked_game_for(&config, &backup.name) {
            Some(id) => format!("-> {id}"),
            None => "(no tracked game with this name)".to_string(),
        };
        println!(
            "  {:<40} {:>4} file(s) {:>10}  {}  {target}",
            backup.name,
            backup.files,
            format!("{} KB", backup.bytes.div_ceil(1024)),
            backup.latest.map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default(),
        );
    }
    println!("\nImport one with: --import-ludusavi <FOLDER> <LUDUSAVI_GAME> [GAME]");
    Ok(())
}

fn import_ludusavi_backup(
    args: &[String],
    folder: &Path,
    backups: &[LudusaviGame],
    backup_name: &str,
    output: Output,
) -> Result<()> {
    let (config_path, mut config) = load()?;
    let wanted = backup_name.to_lowercase();
    let source = backups
        .iter()
        .find(|b| b.name.to_lowercase() == wanted)
        .or_else(|| backups.iter().find(|b| b.name.to_lowercase().contains(&wanted)))
        .with_context(|| format!("No Ludusavi backup named '{backup_name}' in {}", folder.display()))?;
    let id = match args.get(3).filter(|a| !a.starts_with("--")) {
        Some(needle) => find_game_id(&config, needle)?,
        None => tracked_game_for(&config, &source.name).with_context(|| {
            format!("No tracked game is called '{}'. Name the target game as a third argument.", source.name)
        })?,
    };
    if running_game_ids(&config).contains(&id) {
        bail!("That game is running. Close it first, or it will overwrite the imported saves.");
    }
    let target = config.games.iter().find(|g| g.id == id).context("game vanished")?;
    let plan = plan_import(&source.dir, target)?;
    if output == Output::Text {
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
    let outcome = import_into_game(&config, &source.dir, &id)?;
    // Record the imported state as a snapshot so it shows up in the timeline.
    let options = SyncOptions {
        remote: config.remote_mode(),
        label: Some("Imported from Ludusavi"),
        ..Default::default()
    };
    let snapshot = sync_games(&mut config, std::slice::from_ref(&id), options);
    save_config(&config_path, &config)?;
    match output {
        Output::Json => {
            print_json(&serde_json::json!({ "import": outcome, "snapshot": snapshot.as_ref().ok() }))?
        }
        Output::Text => {
            let previous = match &outcome.safety_backup {
                Some(zip) => format!(" The files that were there before are in {}.", zip.display()),
                None => String::new(),
            };
            println!("Imported {} file(s).{previous}", outcome.restored);
        }
    }
    snapshot?;
    Ok(())
}

pub(super) fn run_reinstate(source: Option<&str>) -> Result<Exit> {
    let (config_path, mut config) = load()?;
    let fallback = crate::config::default_data_dir().join("restored_saves");
    let outcome = reinstate_full_structure(&mut config, source, &fallback)?;
    save_config(&config_path, &config)?;
    println!(
        "Re-instated {} game(s), restored {} file(s), and imported {} save state label(s).",
        outcome.games_reinstated, outcome.files_restored, outcome.labels_restored
    );
    Ok(Exit::Success)
}
