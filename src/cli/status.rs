//! `--status`: settings and every tracked game with its state.

use super::{CliResult, Exit, Output, load_db, print_json, running_game_ids};
use crate::config::redact_url_credentials;
use crate::context::AppContext;
use crate::detect::version::detect_installed_version_with_meta;
use crate::game_version::provider_roots_for;
use crate::git_program::git_program;
use crate::models::{AppConfig, GameEntry, GameId, Platform, VersionTracking};
use crate::providers::find_multi_provider_groups;
use crate::steam_accounts::{display_name_of, gather_steam_accounts};
use crate::sync_engine::{
    HealthInputs, LiveState, ProcessState, game_health, live_state,
    repo_subpath_for_game, shared_save_folders,
};
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn print_status(ctx: &AppContext, output: Output) -> CliResult<Exit> {
    let config_path = ctx.paths().config_path.clone();
    let config = ctx.config_store().load_read_only(&config_path)?;
    let running = running_game_ids(&config);
    match output {
        Output::Json => print_json(&status_as_json(&config, &config_path, &running))?,
        Output::Text => {
            print_settings(ctx, &config, &config_path);
            print_launchers(&config);
            print_games(&config, &running);
            print_store_warnings(&config);
        }
    }
    Ok(Exit::Success)
}

fn health_inputs<'a>(
    config: &AppConfig,
    game: &GameEntry,
    running: &BTreeSet<GameId>,
    live: Option<&'a LiveState>,
) -> HealthInputs<'a> {
    HealthInputs {
        process: ProcessState::of(&game.id, running),
        store: config.store_state(game.provider),
        live,
    }
}

fn unreadable_as_json(live: &LiveState) -> Vec<serde_json::Value> {
    live.unreadable
        .iter()
        .map(|place| serde_json::json!({ "path": place.path, "reason": place.reason }))
        .collect()
}

fn status_as_json(
    config: &AppConfig,
    config_path: &Path,
    running: &BTreeSet<GameId>,
) -> serde_json::Value {
    let games: Vec<serde_json::Value> = config
        .games
        .iter()
        .map(|g| {
            let live = (!g.is_placeholder()).then(|| live_state(config, g));
            let steam_accounts: Vec<serde_json::Value> = g
                .steam_account_roots()
                .into_iter()
                .map(|r| {
                    serde_json::json!({
                        "account_id": r.account,
                        "label": config.steam_account_label(&r.account),
                        "enabled": r.enabled,
                        "path": r.path,
                    })
                })
                .collect();
            let game_version = if g.version_tracking == VersionTracking::Off {
                None
            } else {
                let roots = provider_roots_for(config, g.provider);
                detect_installed_version_with_meta(g, &roots)
                    .map(|d| d.version)
                    .or_else(|| g.version_state.installed.clone())
            };
            let version_tracking = match g.version_tracking {
                VersionTracking::Off => "off",
                VersionTracking::Auto => "auto",
                VersionTracking::Manual => "manual",
            };
            serde_json::json!({
                "id": g.id,
                "name": g.name,
                "provider": g.provider.slug(),
                "enabled": g.enabled,
                "located": !g.is_placeholder(),
                "running": running.contains(&g.id),
                "state": game_health(g, health_inputs(config, g, running, live.as_ref())).label(),
                "files": live.as_ref().map(|l| l.files).unwrap_or(0),
                "unreadable": live.as_ref().map(unreadable_as_json).unwrap_or_default(),
                "save_dir": g.save_dir,
                "active_profile": g.active_profile,
                "conflict": g.sync_state.conflict.is_some(),
                "version_tracking": version_tracking,
                "game_version": game_version,
                "trial": g.trial.as_ref().map(|t| serde_json::json!({
                    "description": t.source_label,
                    "started_at": t.started_at,
                    "track_changes": t.track_changes,
                })),
                "last_synced_at": g.last_synced_at,
                "last_sync_status": g.last_sync_status,
                "steam_accounts": steam_accounts,
            })
        })
        .collect();
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "git": git_program().describe(),
        "machine": config.machine_name,
        "config": config_path,
        "repository": config.local_repo_path,
        "sync_enabled": config.sync_enabled,
        "steam_account_labels": config.steam_account_labels,
        "shared_save_folders": shared_save_folders(config),
        "games": games,
    })
}

fn print_settings(ctx: &AppContext, config: &AppConfig, config_path: &Path) {
    outln!(
        "SaveVault {} on {}",
        env!("CARGO_PKG_VERSION"),
        Platform::current().display_name()
    );
    outln!("This PC: {}", config.machine_name);
    outln!("Git: {}", git_program().describe());
    outln!("Config: {}", config_path.display());
    outln!("Local repository: {}", config.local_repo_path.display());
    let cloud = match (config.custom_remote(), config.auth.has_remote_credentials()) {
        (Some(url), _) => format!("custom remote {}", redact_url_credentials(url)),
        (None, true) => format!(
            "GitHub {}/{}",
            config.auth.github_username(),
            config.repo_name
        ),
        (None, false) => "not connected (snapshots stay on this PC)".to_string(),
    };
    let automatic = if config.sync_enabled { "on" } else { "off" };
    outln!("Cloud: {cloud} | automatic sync: {automatic}");
    outln!("Schedule: {}", config.global_sync_rate.display_label());
    outln!(
        "Snapshot when a game closes: {} | safety backups: {} (keep {})",
        config.backup_on_game_exit,
        config.safety_backups,
        config.safety_backup_keep
    );
    match load_db(ctx) {
        Some(db) => outln!(
            "Save location database: {} games{}",
            db.len(),
            db.meta
                .fetched_at
                .map(|t| format!(", fetched {}", t.format("%Y-%m-%d")))
                .unwrap_or_default()
        ),
        None => {
            outln!("Save location database: not downloaded yet (run --update-db)")
        }
    }
    if !config.steam_account_labels.is_empty() {
        let labels: Vec<String> = config
            .steam_account_labels
            .iter()
            .map(|(id, label)| format!("{id}={label}"))
            .collect();
        outln!("Steam account labels: {}", labels.join(", "));
    }
}

fn print_launchers(config: &AppConfig) {
    outln!("\nLaunchers:");
    for library in &config.provider_libraries {
        let found = library.library_paths.iter().filter(|p| p.exists()).count();
        let tracked = config
            .games
            .iter()
            .filter(|g| g.provider == library.provider)
            .count();
        let paused = if !library.enabled && tracked > 0 {
            format!(", {tracked} tracked game(s) paused")
        } else {
            String::new()
        };
        outln!(
            "  {:<24} {} ({found}/{} folders found{paused})",
            library.provider.display_name(),
            if library.enabled { "on " } else { "off" },
            library.library_paths.len()
        );
    }
}

fn print_games(config: &AppConfig, running: &BTreeSet<GameId>) {
    let discovered_accounts = gather_steam_accounts(&config.provider_libraries);
    outln!("\nGames ({}):", config.games.len());
    for g in &config.games {
        let live = (!g.is_placeholder()).then(|| live_state(config, g));
        let health = game_health(g, health_inputs(config, g, running, live.as_ref()));
        let profile = if g.profiles.is_empty() {
            String::new()
        } else {
            format!(" | profile: {}", g.profile_name(&g.active_profile))
        };
        outln!(
            "  [{:<10}] {:<44} {:<20} {} file(s){profile}",
            g.provider.display_name(),
            g.name,
            health.label(),
            live.as_ref().map(|l| l.files).unwrap_or(0),
        );
        let saves = if g.is_placeholder() {
            "(not located on this PC)".to_string()
        } else {
            g.save_dir.display().to_string()
        };
        outln!("      saves: {saves}");
        for place in live.iter().flat_map(|l| &l.unreadable) {
            outln!(
                "      could not be read: {} ({}); its last saved copy was kept",
                place.path.display(),
                place.reason
            );
        }
        if let Some(d) = &g.detection {
            outln!(
                "      found by: {} ({}%) - {}",
                d.source.display_name(),
                d.confidence,
                d.reason
            );
        }
        let steam_accounts = g.steam_account_roots();
        if steam_accounts.len() >= 2 {
            let formatted: Vec<String> = steam_accounts
                .iter()
                .map(|a| {
                    format!(
                        "{} [{}]",
                        config.format_steam_account(
                            &a.account,
                            display_name_of(&discovered_accounts, &a.account)
                        ),
                        if a.enabled { "on" } else { "off" }
                    )
                })
                .collect();
            outln!("      steam accounts: {}", formatted.join(", "));
        }
        if g.version_tracking != VersionTracking::Off {
            let roots = provider_roots_for(config, g.provider);
            let detected = detect_installed_version_with_meta(g, &roots)
                .map(|d| d.version)
                .or_else(|| g.version_state.installed.clone());
            match detected {
                Some(v) => {
                    outln!("      version: {} ({})", v.name, v.source.display_name())
                }
                None => outln!(
                    "      version: not reported ({})",
                    g.version_tracking.display_name()
                ),
            }
        }
        outln!(
            "      repository folder: {}",
            repo_subpath_for_game(g, config.repo_layout()).display()
        );
    }
}

fn print_store_warnings(config: &AppConfig) {
    let shared = shared_save_folders(config);
    if !shared.is_empty() {
        outln!(
            "\nWARNING: these folders are tracked as a whole by more than one game;"
        );
        outln!(
            "restoring one of the games would roll the others back too. Limit each game to its own files:"
        );
        for s in &shared {
            outln!("  - {}: {}", s.folder.display(), s.games.join(", "));
        }
    }
    let multi = find_multi_provider_groups(&config.games);
    if !multi.is_empty() {
        outln!("\nOwned on several stores:");
        for (slug, providers) in multi {
            let names: Vec<&str> = providers.iter().map(|p| p.display_name()).collect();
            outln!("  - {}: {}", slug, names.join(", "));
        }
    }
}
