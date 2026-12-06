//! Snapshots and profiles: `--history`, `--restore`, `--delete-snapshot`, `--delete-backup`,
//! `--compact-history`, `--profiles`, `--new-profile`, `--switch-profile`.

use super::{
    CliError, CliResult, Exit, Output, arg, find_game_id, load, print_json,
    running_game_ids,
};
use crate::context::AppContext;
use crate::git_ops::Revision;
use crate::models::GameEntry;
use crate::profiles::{
    ProfileStart, create_profile, profile_summaries, switch_profile,
};
use crate::sync_engine::{
    CompactionSummary, GameTracking, compact_snapshot_history, compute_snapshot_sizes,
    delete_snapshot, human_bytes, list_snapshots, preview_restore, purge_game_backups,
    rollback_game_to_commit,
};
use anyhow::{Context, Result};

const HISTORY_LIMIT: usize = 100;

pub(super) fn print_history(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let (_, config) = load(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?;
    let mut snapshots =
        list_snapshots(&config, &id, &game.active_profile, HISTORY_LIMIT)?;
    let sizes = compute_snapshot_sizes(&config, &id, &game.active_profile, &snapshots);
    for snapshot in &mut snapshots {
        snapshot.size_bytes = sizes.get(&snapshot.commit_hash).copied();
    }
    if output == Output::Json {
        print_json(&serde_json::json!({
            "game": game.id,
            "profile": game.active_profile,
            "snapshots": snapshots,
        }))?;
        return Ok(Exit::Success);
    }
    println!(
        "{} - profile \"{}\"",
        game.name,
        game.profile_name(&game.active_profile)
    );
    for snapshot in snapshots {
        let size = snapshot
            .size_bytes
            .map(human_bytes)
            .unwrap_or_else(|| "-".to_string());
        println!(
            "  {}  {}  {:<10} {:>9}  {}{}",
            snapshot.short_hash,
            snapshot.timestamp,
            snapshot.machine.as_deref().unwrap_or("-"),
            size,
            snapshot.message,
            snapshot
                .label
                .map(|l| format!("  [{l}]"))
                .unwrap_or_default()
        );
    }
    Ok(Exit::Success)
}

pub(super) fn run_restore(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let (config_path, mut config) = load(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let snapshot = arg(args, 2, "snapshot id")?.to_string();
    let force = args.iter().any(|a| a == "--force");
    if running_game_ids(&config).contains(&id) && !force {
        return Err(anyhow::anyhow!(
            "That game is running. Close it first (the game would overwrite the restored saves), or pass --force."
        )
        .into());
    }
    let preview = preview_restore(&config, &id, &Revision::new(&snapshot))?;
    if output == Output::Text {
        println!(
            "Restoring: {} file(s) replaced, {} brought back, {} removed.",
            preview.will_replace.len(),
            preview.will_add.len(),
            preview.will_remove.len()
        );
        for file in preview.will_remove.iter().take(20) {
            println!("  removes  {file}");
        }
    }
    let remote = config.remote_mode();
    let restored =
        rollback_game_to_commit(&mut config, &id, &Revision::new(&snapshot), remote);
    ctx.config_store().save(&config_path, &config)?;
    let restored = restored?;
    match output {
        Output::Json => print_json(&serde_json::json!({
            "restored_files": restored,
            "replaced": preview.will_replace,
            "added": preview.will_add,
            "removed": preview.will_remove,
        }))?,
        Output::Text => {
            println!(
                "Restored {restored} file(s). The previous files are in the safety backups folder."
            )
        }
    }
    Ok(Exit::Success)
}

pub(super) fn run_compact_history(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let keep_days: u32 =
        arg(args, 1, "number of days to keep")?
            .parse()
            .map_err(|_| {
                CliError::Usage(
                    "--compact-history needs a whole number of days, for example 90"
                        .into(),
                )
            })?;
    let (config_path, mut config) = load(ctx)?;
    let remote = config.remote_mode();
    let result = compact_snapshot_history(&mut config, keep_days, remote);
    ctx.config_store().save(&config_path, &config)?;
    let summary = result?;
    match output {
        Output::Json => print_json(&serde_json::json!({ "compacted": summary }))?,
        Output::Text => print_compaction(summary.as_ref(), keep_days),
    }
    let upload_failed = summary.is_some_and(|s| s.uploaded == Some(false));
    Ok(if upload_failed {
        Exit::NeedsAttention
    } else {
        Exit::Success
    })
}

fn print_compaction(summary: Option<&CompactionSummary>, keep_days: u32) {
    let Some(summary) = summary else {
        println!(
            "Nothing to compact: no unlabelled snapshots are older than {keep_days} days."
        );
        return;
    };
    println!(
        "Folded {} old snapshot(s); {} remain. Repository: {} KB -> {} KB.",
        summary.removed_snapshots,
        summary.kept_snapshots,
        summary.repository_bytes_before / 1024,
        summary.repository_bytes_after / 1024
    );
    println!(
        "A full copy of the old history is in {}",
        summary.backup_file.display()
    );
    println!("(restore it with `git clone <that file>`; delete it to free the space).");
    match (summary.uploaded, &summary.upload_error) {
        (Some(true), _) => println!(
            "The cloud copy was replaced. Other PCs follow on their next sync."
        ),
        (Some(false), Some(err)) => {
            println!("Uploading failed and will be retried on the next sync: {err}")
        }
        _ => {}
    }
}

pub(super) fn print_profiles(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let (_, config) = load(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    for profile in profile_summaries(&config, &id) {
        println!(
            "  {} {:<24} id: {:<16} last snapshot: {}",
            if profile.active { "*" } else { " " },
            profile.name,
            if profile.id.is_empty() {
                "(main)"
            } else {
                &profile.id
            },
            profile
                .last_snapshot
                .map(|c| c.timestamp)
                .unwrap_or_else(|| "never".to_string())
        );
    }
    Ok(Exit::Success)
}

pub(super) fn run_new_profile(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let (config_path, mut config) = load(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let name = arg(args, 2, "profile name")?.to_string();
    let no_note = "";
    let profile_id =
        create_profile(&mut config, &id, &name, no_note, ProfileStart::Empty);
    ctx.config_store().save(&config_path, &config)?;
    println!(
        "Created profile \"{name}\" (id: {}). Use --switch-profile to start using it.",
        profile_id?
    );
    Ok(Exit::Success)
}

fn resolve_profile_id(game: &GameEntry, wanted: &str) -> Result<String> {
    game.profile_ids()
        .into_iter()
        .find(|p| {
            p == wanted
                || game.profile_name(p).eq_ignore_ascii_case(wanted)
                || (p.is_empty() && wanted.eq_ignore_ascii_case("main"))
        })
        .with_context(|| format!("No profile '{wanted}'. See --profiles."))
}

pub(super) fn run_switch_profile(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let (config_path, mut config) = load(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let wanted = arg(args, 2, "profile")?.to_string();
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?;
    let profile_id = resolve_profile_id(game, &wanted)?;
    if running_game_ids(&config).contains(&id) {
        return Err(anyhow::anyhow!("Close the game before switching profiles.").into());
    }
    let remote = config.remote_mode();
    let placed = switch_profile(&mut config, &id, &profile_id, remote);
    ctx.config_store().save(&config_path, &config)?;
    println!("Switched; {} file(s) put in place.", placed?);
    Ok(Exit::Success)
}

pub(super) fn run_delete_snapshot(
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
        } else {
            positional.push(&args[i]);
            i += 1;
        }
    }
    let game_arg = positional
        .first()
        .copied()
        .ok_or_else(|| CliError::Usage("Missing game. See --help.".into()))?;
    let snapshot = positional
        .get(1)
        .copied()
        .ok_or_else(|| CliError::Usage("Missing snapshot id. See --help.".into()))?
        .to_string();
    if positional.len() > 2 {
        return Err(CliError::Usage(format!(
            "Unexpected argument: {}. See --help.",
            positional[2]
        )));
    }

    let (config_path, mut config) = load(ctx)?;
    let id = find_game_id(&config, game_arg)?;
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?;
    let profile_id = match profile_opt {
        Some(wanted) => resolve_profile_id(game, wanted)?,
        None => game.active_profile.clone(),
    };
    let remote = config.remote_mode();
    let result = delete_snapshot(
        &mut config,
        &id,
        &profile_id,
        &Revision::new(&snapshot),
        remote,
    );
    ctx.config_store().save(&config_path, &config)?;
    let outcome = result?;

    match output {
        Output::Json => {
            print_json(&serde_json::json!({ "deleted_snapshot": outcome }))?
        }
        Output::Text => {
            let short = &outcome.deleted_commit[..outcome.deleted_commit.len().min(7)];
            println!(
                "Deleted snapshot {short} ({} snapshot(s) remain). Repository: {} KB -> {} KB.",
                outcome.remaining_snapshots,
                outcome.repository_bytes_before / 1024,
                outcome.repository_bytes_after / 1024,
            );
            println!("Live save files on disk were not touched.");
            match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => println!("The cloud copy was updated."),
                (Some(false), Some(err)) => {
                    println!(
                        "Uploading failed and will be retried on the next sync: {err}"
                    )
                }
                _ => {}
            }
        }
    }
    Ok(if outcome.uploaded == Some(false) {
        Exit::NeedsAttention
    } else {
        Exit::Success
    })
}

pub(super) fn run_delete_backup(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let mut positional: Vec<&str> = Vec::new();
    let mut remove_game = false;
    for arg_val in args.iter().skip(1) {
        if arg_val == "--remove" {
            remove_game = true;
        } else {
            positional.push(arg_val);
        }
    }
    let game_arg = positional
        .first()
        .copied()
        .ok_or_else(|| CliError::Usage("Missing game. See --help.".into()))?;
    if positional.len() > 1 {
        return Err(CliError::Usage(format!(
            "Unexpected argument: {}. See --help.",
            positional[1]
        )));
    }

    let (config_path, mut config) = load(ctx)?;
    let id = find_game_id(&config, game_arg)?;
    let tracking = if remove_game {
        GameTracking::RemoveGame
    } else {
        GameTracking::KeepTracked
    };
    let remote = config.remote_mode();
    let result = purge_game_backups(&mut config, &id, tracking, remote);
    ctx.config_store().save(&config_path, &config)?;
    let outcome = result?;

    match output {
        Output::Json => print_json(&serde_json::json!({ "deleted_backup": outcome }))?,
        Output::Text => {
            println!(
                "Deleted all backups for '{}' ({} safety zip(s), {} trial log(s)). Repository: {} KB -> {} KB.",
                outcome.game_name,
                outcome.safety_backups_deleted,
                outcome.trials_deleted,
                outcome.repository_bytes_before / 1024,
                outcome.repository_bytes_after / 1024,
            );
            if outcome.removed_from_config {
                println!(
                    "Removed '{}' from the tracked games list.",
                    outcome.game_name
                );
            }
            println!("Live save files on disk were not touched.");
            match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => println!("The cloud copy was updated."),
                (Some(false), Some(err)) => {
                    println!(
                        "Uploading failed and will be retried on the next sync: {err}"
                    )
                }
                _ => {}
            }
        }
    }
    Ok(if outcome.uploaded == Some(false) {
        Exit::NeedsAttention
    } else {
        Exit::Success
    })
}
