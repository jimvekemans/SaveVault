//! Per-game version tracking configuration and inspection: `--versions`, `--game-version`.

use super::{
    CliError, CliResult, Exit, Output, arg, find_game_id, load_for_update, print_json,
};
use crate::context::AppContext;
use crate::detect::version::detect_installed_version_with_meta;
use crate::game_version::{
    observe_installed_version_with_roots, provider_roots_for, summarize_versions,
};
use crate::models::{GameEntry, GameVersion, VersionTracking};
use crate::sync_engine::list_snapshots;
use anyhow::Context;
use chrono::Utc;

const VERSIONS_SNAPSHOT_LIMIT: usize = 1000;

fn tracking_slug(tracking: VersionTracking) -> &'static str {
    match tracking {
        VersionTracking::Off => "off",
        VersionTracking::Auto => "auto",
        VersionTracking::Manual => "manual",
    }
}

fn resolved_installed_version(
    config: &crate::models::AppConfig,
    game: &GameEntry,
) -> Option<GameVersion> {
    if game.version_tracking == VersionTracking::Off {
        return None;
    }
    let roots = provider_roots_for(config, game.provider);
    detect_installed_version_with_meta(game, &roots)
        .map(|d| d.version)
        .or_else(|| game.version_state.installed.clone())
}

pub(super) fn print_versions(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let mut positional: Vec<&str> = Vec::new();
    let mut profile_opt: Option<&str> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--profile" {
            let val = args.get(i + 1).map(String::as_str).ok_or_else(|| {
                CliError::Usage("Missing profile after --profile. See --help.".into())
            })?;
            profile_opt = Some(val);
            i += 2;
        } else if args[i].starts_with("--") {
            return Err(CliError::Usage(format!(
                "Unknown option for --versions: {}. See --versions --help.",
                args[i]
            )));
        } else {
            positional.push(&args[i]);
            i += 1;
        }
    }
    let game_arg = positional.first().copied().ok_or_else(|| {
        CliError::Usage("Missing game. See --versions --help.".into())
    })?;
    if positional.len() > 1 {
        return Err(CliError::Usage(format!(
            "Unexpected argument: {}. See --versions --help.",
            positional[1]
        )));
    }

    let config = ctx
        .config_store()
        .load_read_only(&ctx.resolved_paths().paths.config_path)?;
    let id = find_game_id(&config, game_arg)?;
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?;
    let profile_id = match profile_opt {
        Some(wanted) => super::history::resolve_profile_id(game, wanted)?,
        None => game.active_profile.clone(),
    };
    let installed = resolved_installed_version(&config, game);
    let snapshots = list_snapshots(&config, &id, &profile_id, VERSIONS_SNAPSHOT_LIMIT)?;
    let versions = summarize_versions(&config, &id, &profile_id, &snapshots);

    if output == Output::Json {
        print_json(&serde_json::json!({
            "game": game.id,
            "name": game.name,
            "profile": profile_id,
            "tracking": tracking_slug(game.version_tracking),
            "manual_version": game.manual_version,
            "installed": installed,
            "versions": versions,
        }))?;
        return Ok(Exit::Success);
    }

    outln!(
        "{} - profile \"{}\"",
        game.name,
        game.profile_name(&profile_id)
    );
    outln!("Version tracking: {}", game.version_tracking.display_name());
    match installed {
        Some(v) => {
            outln!("Installed: {} ({})", v.name, v.source.display_name());
        }
        None if game.version_tracking != VersionTracking::Off => {
            outln!("Installed: not reported by launcher");
        }
        None => {}
    }

    if versions.is_empty() {
        outln!("No version-tagged snapshots recorded yet.");
        return Ok(Exit::Success);
    }

    outln!();
    outln!(
        "  {:<28} {:>9}  {:<25}  CHECKPOINT",
        "VERSION",
        "SNAPSHOTS",
        "NEWEST"
    );
    for entry in versions {
        let ver_label = if entry.version.key.as_str() == entry.version.name {
            entry.version.name
        } else {
            format!("{} ({})", entry.version.name, entry.version.key)
        };
        let cp = entry
            .checkpoint_commit
            .as_deref()
            .map(|h| &h[..h.len().min(7)])
            .unwrap_or("-");
        outln!(
            "  {:<28} {:>9}  {:<25}  {}",
            ver_label,
            entry.snapshot_count,
            entry.newest_timestamp,
            cp
        );
    }
    Ok(Exit::Success)
}

pub(super) fn run_game_version(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let game_arg = arg(args, 1, "game")?;
    let raw_mode = arg(args, 2, "auto|off|VERSION")?;
    if args.len() > 3 {
        return Err(CliError::Usage(format!(
            "Unexpected argument: {}. See --game-version --help.",
            args[3]
        )));
    }
    let trimmed = raw_mode.trim();
    if trimmed.is_empty() {
        return Err(CliError::Usage(
            "Version cannot be empty; pass auto, off, or a version name.".into(),
        ));
    }

    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, game_arg)?;
    let idx = config
        .games
        .iter()
        .position(|g| g.id == id)
        .context("game vanished")?;
    let roots = provider_roots_for(&config, config.games[idx].provider);

    {
        let game = &mut config.games[idx];
        match trimmed {
            "auto" => {
                game.version_tracking = VersionTracking::Auto;
                game.manual_version = None;
                observe_installed_version_with_roots(game, &roots, Utc::now());
            }
            "off" => {
                game.version_tracking = VersionTracking::Off;
                game.manual_version = None;
            }
            manual => {
                game.version_tracking = VersionTracking::Manual;
                game.manual_version = Some(manual.to_string());
                observe_installed_version_with_roots(game, &roots, Utc::now());
            }
        }
    }

    loaded.save(ctx, &config)?;
    let game = &config.games[idx];
    let installed = resolved_installed_version(&config, game);

    if output == Output::Json {
        print_json(&serde_json::json!({
            "game": game.id,
            "name": game.name,
            "tracking": tracking_slug(game.version_tracking),
            "manual_version": game.manual_version,
            "installed": installed,
        }))?;
        return Ok(Exit::Success);
    }

    match game.version_tracking {
        VersionTracking::Off => {
            outln!("{}: version tracking turned off.", game.name);
        }
        VersionTracking::Auto => match installed {
            Some(v) => outln!(
                "{}: automatic version tracking enabled (currently {} via {}).",
                game.name,
                v.name,
                v.source.display_name()
            ),
            None => outln!(
                "{}: automatic version tracking enabled (launcher has not reported a version).",
                game.name
            ),
        },
        VersionTracking::Manual => outln!(
            "{}: version set manually to '{}'.",
            game.name,
            game.manual_version.as_deref().unwrap_or("")
        ),
    }
    Ok(Exit::Success)
}
