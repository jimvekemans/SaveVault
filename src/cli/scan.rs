//! Finding games: `--scan`, `--detect`, `--protect`, `--launch`, `--update-db`, `--import-db`.

use super::{
    CliResult, Exit, arg, ensure_db, find_game_id, load, load_db, load_for_update,
};
use crate::context::AppContext;
use crate::detect::db::{
    Refresh, UpdateOutcome, import_manifest_file, update_database,
};
use crate::detect::{
    AUTO_ENABLE_CONFIDENCE, Detection, LARGE_SECONDARY_ROOT_BYTES, ScanSummary,
    merge_scan_results_on, scan_installed_games_on,
};
use crate::models::{AccountSync, AppConfig, GameEntry};
use crate::plugins::{MOUSE_LOOK, MOUSE_LOOK_PROGRAM};
use crate::providers::{locate_tracked_game, older_game_id};
use crate::retroarch::{BridgeLaunch, BridgeLifetime, launch_retroarch_game};
use crate::steam_accounts::{
    DiscoveredSteamAccount, display_name_of, gather_steam_accounts,
};
use anyhow::Context;
use std::path::Path;

pub(super) fn run_scan(ctx: &AppContext) -> CliResult<Exit> {
    let (loaded, mut config) = load_for_update(ctx)?;
    let db = ensure_db(ctx, &config);
    let scanned = scan_installed_games_on(
        ctx.host_dirs(),
        &config.provider_libraries,
        db.as_ref(),
        config.config_roots(),
    );
    print_scanned_games(&config, &scanned);

    let summary = merge_scan_results_on(ctx.host_dirs(), &mut config, scanned);
    print_scan_summary(&config, &summary);
    loaded.save(ctx, &config)?;
    outln!("\n{}", ctx.config_store().describe_save(&config));
    Ok(Exit::Success)
}

fn print_scanned_games(config: &AppConfig, scanned: &[(GameEntry, Detection)]) {
    let discovered_accounts = gather_steam_accounts(&config.provider_libraries);
    outln!("Installed games found: {}\n", scanned.len());
    for (game, detection) in scanned {
        let mark = if detection.info.confidence >= AUTO_ENABLE_CONFIDENCE {
            "ok "
        } else {
            " ? "
        };
        outln!(
            "[{mark}] [{:<10}] {:<44} {:>3}%  {}",
            game.provider.display_name(),
            game.name,
            detection.info.confidence,
            detection.info.source.display_name()
        );
        print_detected_locations(config, &discovered_accounts, detection);
    }
}

fn print_detected_locations(
    config: &AppConfig,
    discovered_accounts: &[DiscoveredSteamAccount],
    detection: &Detection,
) {
    for (i, root) in detection.saves.iter().enumerate() {
        let include = if root.include.is_empty() {
            String::new()
        } else {
            format!("  [{}]", root.include.join(", "))
        };
        let acct_tag = root
            .steam_account_id
            .as_ref()
            .map(|account| {
                let persona = display_name_of(discovered_accounts, account);
                format!("  <{}>", config.format_steam_account(account, persona))
            })
            .unwrap_or_default();
        outln!(
            "        {} {}{include}{acct_tag}  ({} file(s), {:.1} MB)",
            if i == 0 { "saves:" } else { "  also:" },
            root.path.display(),
            root.stats.files,
            root.stats.bytes as f64 / 1_048_576.0
        );
    }
    for root in &detection.configs {
        outln!(
            "        settings: {} ({} file(s))",
            root.path.display(),
            root.stats.files
        );
    }
    for source in &detection.mod_sources {
        outln!("        mods: {} ({})", source.path.display(), source.label);
    }
    if detection.saves.is_empty() {
        outln!("        {}", detection.info.reason);
    }
}

fn print_scan_summary(config: &AppConfig, summary: &ScanSummary) {
    outln!(
        "\n{} new game(s), {} located, {} with a better location available, {} need a look.",
        summary.added.len(),
        summary.located.len(),
        summary.suggestions.len(),
        summary.needs_review.len()
    );
    for (id, detection) in &summary.suggestions {
        let game = config.games.iter().find(|g| g.id == id);
        if let (Some(game), Some(root)) = (game, detection.saves.first()) {
            outln!(
                "  suggestion for {}:\n      now:    {}\n      better: {}",
                game.name,
                game.save_dir.display(),
                root.path.display()
            );
        }
    }
    for added in &summary.account_folders_added {
        let game = config
            .games
            .iter()
            .find(|g| g.id == added.game)
            .map_or(added.game.as_str(), |g| g.name.as_str());
        let note = match added.sync {
            AccountSync::On => String::new(),
            AccountSync::Off => format!(
                " (left off: over {} MB; turn it on with --steam-accounts)",
                LARGE_SECONDARY_ROOT_BYTES / 1_048_576
            ),
        };
        outln!(
            "  new Steam account folder for {game}: {} at {}{note}",
            config.format_steam_account(&added.account, None),
            added.path.display()
        );
    }
}

pub(super) fn run_protect(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let needle = arg(args, 1, "game or provider")?.to_lowercase();
    let (loaded, mut config) = load_for_update(ctx)?;
    let db = load_db(ctx);
    let scanned = scan_installed_games_on(
        ctx.host_dirs(),
        &config.provider_libraries,
        db.as_ref(),
        config.config_roots(),
    );
    let mut added = Vec::new();
    for (mut game, _) in scanned {
        let matches = game.id.as_str().to_lowercase().contains(&needle)
            || game.name.to_lowercase().contains(&needle)
            || game.provider.slug() == needle;
        let already_tracked = locate_tracked_game(&config.games, &mut game).is_some();
        if matches && !already_tracked {
            let older_id = older_game_id(game.provider, &game.name);
            config
                .ignored_game_ids
                .retain(|id| id != &game.id && *id != older_id);
            added.push(game.id.clone());
            config.games.push(game);
        }
    }
    loaded.save(ctx, &config)?;
    outln!(
        "Protected {} matching game(s): {}",
        added.len(),
        added.join(", ")
    );
    Ok(Exit::Success)
}

pub(super) fn run_launch(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let needle = arg(args, 1, "game")?;
    let (config_path, config) = load(ctx)?;
    let id = find_game_id(&config, needle)?;
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?;
    let helper = ctx.plugins().helper(MOUSE_LOOK, MOUSE_LOOK_PROGRAM);
    let pid = launch_retroarch_game(
        &config_path,
        &config,
        game,
        BridgeLaunch {
            helper: helper.as_deref(),
            lifetime: BridgeLifetime::EndsWithRetroArch,
        },
    )?;
    outln!("Launched {} in RetroArch (PID {pid}).", game.name);
    let wants_mouse_look = config.mouse_keyboard_controls.is_on()
        && game.retroarch.as_ref().is_some_and(|m| m.kbm_enabled);
    if wants_mouse_look && helper.is_none() {
        outln!(
            "Mouse look is off for this run: its plugin is not installed. Install it with \
             `save_game_manager --install-plugin {MOUSE_LOOK}`."
        );
    }
    Ok(Exit::Success)
}

pub(super) fn run_update_db(ctx: &AppContext) -> CliResult<Exit> {
    match update_database(&ctx.paths().db_dir, Refresh::Now)? {
        UpdateOutcome::Updated { games } => {
            outln!("Save location database updated: {games} games.")
        }
        UpdateOutcome::NotModified | UpdateOutcome::Fresh => {
            outln!("Save location database is already current.")
        }
    }
    Ok(Exit::Success)
}

pub(super) fn run_import_db(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let manifest = Path::new(arg(args, 1, "manifest file")?);
    let games = import_manifest_file(manifest, &ctx.paths().db_dir)?;
    outln!("Save location database built from file: {games} games.");
    Ok(Exit::Success)
}
