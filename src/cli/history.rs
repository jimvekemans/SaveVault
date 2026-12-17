//! Snapshots and profiles: `--history`, `--restore`, `--delete-snapshot`, `--delete-backup`,
//! `--compact-history`, `--profiles`, `--new-profile`, `--switch-profile`.

use super::sync::remote_for_upload;
use super::{
    CliError, CliResult, Exit, Output, arg, find_game_id, load, load_for_update,
    print_json, running_game_ids,
};
use crate::context::AppContext;
use crate::detect::version::detect_installed_version_with_meta;
use crate::game_version::{
    provider_roots_for, resolve_last_snapshot_on, version_mismatch,
};
use crate::git_ops::Revision;
use crate::models::{GameEntry, VersionTracking};
use crate::overwrite::RunningGames;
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
    outln!(
        "{} - profile \"{}\"",
        game.name,
        game.profile_name(&game.active_profile)
    );
    for snapshot in snapshots {
        let size = snapshot
            .size_bytes
            .map(human_bytes)
            .unwrap_or_else(|| "-".to_string());
        outln!(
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
    let mut positional: Vec<&str> = Vec::new();
    let mut last_on: Option<&str> = None;
    let mut force = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--force" => {
                force = true;
                i += 1;
            }
            "--last-on" => {
                let val = args.get(i + 1).map(String::as_str).ok_or_else(|| {
                    CliError::Usage(
                        "Missing version after --last-on. See --restore --help.".into(),
                    )
                })?;
                last_on = Some(val);
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(CliError::Usage(format!(
                    "Unknown option for --restore: {other}. See --restore --help."
                )));
            }
            _ => {
                positional.push(&args[i]);
                i += 1;
            }
        }
    }
    let game_arg = positional
        .first()
        .copied()
        .ok_or_else(|| CliError::Usage("Missing game. See --restore --help.".into()))?;
    if last_on.is_some() && positional.len() > 1 {
        return Err(CliError::Usage(
            "Pass either <SNAPSHOT> or --last-on <VERSION>, not both.".into(),
        ));
    }
    if positional.len() > 2 {
        return Err(CliError::Usage(format!(
            "Unexpected argument: {}. See --restore --help.",
            positional[2]
        )));
    }

    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, game_arg)?;
    let running_ids = running_game_ids(&config);
    if running_ids.contains(&id) && !force {
        return Err(anyhow::anyhow!(
            "That game is running. Close it first (the game would overwrite the restored saves), or pass --force."
        )
        .into());
    }
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?
        .clone();
    let revision = match last_on {
        Some(ver) => resolve_last_snapshot_on(&config, &id, &game.active_profile, ver)
            .map_err(|err| CliError::Usage(format!("{err:#}")))?,
        None => {
            let snap = positional.get(1).copied().ok_or_else(|| {
                CliError::Usage(
                    "Missing snapshot id (or pass --last-on <VERSION>). See --restore --help."
                        .into(),
                )
            })?;
            Revision::new(snap)
        }
    };
    let preview = preview_restore(&config, &id, &revision)?;
    let installed = if game.version_tracking == VersionTracking::Off {
        None
    } else {
        let roots = provider_roots_for(&config, game.provider);
        detect_installed_version_with_meta(&game, &roots)
            .map(|d| d.version)
            .or_else(|| game.version_state.installed.clone())
    };
    let mismatch =
        version_mismatch(preview.snapshot_version.as_ref(), installed.as_ref());
    if output == Output::Text {
        outln!(
            "Restoring: {} file(s) replaced, {} brought back, {} removed.",
            preview.will_replace.len(),
            preview.will_add.len(),
            preview.will_remove.len()
        );
        for file in preview.will_remove.iter().take(20) {
            outln!("  removes  {file}");
        }
        if let Some(m) = &mismatch {
            outln!("Warning: {}", m.summary());
        }
    }
    let remote = remote_for_upload(&config);
    // `--force` is the player's word that nothing is writing to the folder.
    let running = if force {
        RunningGames::CheckedByCaller
    } else {
        RunningGames::Known(&running_ids)
    };
    let restored =
        rollback_game_to_commit(&mut config, &id, &revision, remote, running);
    loaded.save(ctx, &config)?;
    let restored = restored?;
    match output {
        Output::Json => print_json(&serde_json::json!({
            "restored_files": restored,
            "replaced": preview.will_replace,
            "added": preview.will_add,
            "removed": preview.will_remove,
            "version_warning": mismatch.as_ref().map(|m| m.summary()),
        }))?,
        Output::Text => {
            outln!(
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
    let (loaded, mut config) = load_for_update(ctx)?;
    let remote = remote_for_upload(&config);
    let result = compact_snapshot_history(&mut config, keep_days, remote);
    loaded.save(ctx, &config)?;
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
        outln!(
            "Nothing to compact: no unlabelled snapshots are older than {keep_days} days."
        );
        return;
    };
    outln!(
        "Folded {} old snapshot(s); {} remain. Repository: {} KB -> {} KB.",
        summary.removed_snapshots,
        summary.kept_snapshots,
        summary.repository_bytes_before / 1024,
        summary.repository_bytes_after / 1024
    );
    outln!(
        "A full copy of the old history is in {}",
        summary.backup_file.display()
    );
    outln!("(restore it with `git clone <that file>`; delete it to free the space).");
    match (summary.uploaded, &summary.upload_error) {
        (Some(true), _) => {
            outln!("The cloud copy was replaced. Other PCs follow on their next sync.")
        }
        (Some(false), Some(err)) => {
            outln!("Uploading failed and will be retried on the next sync: {err}")
        }
        _ => {}
    }
}

pub(super) fn print_profiles(ctx: &AppContext, args: &[String]) -> CliResult<Exit> {
    let (_, config) = load(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    for profile in profile_summaries(&config, &id) {
        outln!(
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
    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let name = arg(args, 2, "profile name")?.to_string();
    let no_note = "";
    let profile_id =
        create_profile(&mut config, &id, &name, no_note, ProfileStart::Empty);
    loaded.save(ctx, &config)?;
    outln!(
        "Created profile \"{name}\" (id: {}). Use --switch-profile to start using it.",
        profile_id?
    );
    Ok(Exit::Success)
}

pub(super) fn resolve_profile_id(game: &GameEntry, wanted: &str) -> Result<String> {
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
    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let wanted = arg(args, 2, "profile")?.to_string();
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?;
    let profile_id = resolve_profile_id(game, &wanted)?;
    let running_ids = running_game_ids(&config);
    if running_ids.contains(&id) {
        return Err(anyhow::anyhow!("Close the game before switching profiles.").into());
    }
    let remote = remote_for_upload(&config);
    let placed = switch_profile(
        &mut config,
        &id,
        &profile_id,
        remote,
        RunningGames::Known(&running_ids),
    );
    loaded.save(ctx, &config)?;
    outln!("Switched; {} file(s) put in place.", placed?);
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

    let (loaded, mut config) = load_for_update(ctx)?;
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
    let remote = remote_for_upload(&config);
    let result = delete_snapshot(
        &mut config,
        &id,
        &profile_id,
        &Revision::new(&snapshot),
        remote,
    );
    loaded.save(ctx, &config)?;
    let outcome = result?;

    match output {
        Output::Json => {
            print_json(&serde_json::json!({ "deleted_snapshot": outcome }))?
        }
        Output::Text => {
            let short = &outcome.deleted_commit[..outcome.deleted_commit.len().min(7)];
            outln!(
                "Deleted snapshot {short} ({} snapshot(s) remain). Repository: {} KB -> {} KB.",
                outcome.remaining_snapshots,
                outcome.repository_bytes_before / 1024,
                outcome.repository_bytes_after / 1024,
            );
            outln!("Live save files on disk were not touched.");
            match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => outln!("The cloud copy was updated."),
                (Some(false), Some(err)) => {
                    outln!(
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

    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, game_arg)?;
    let tracking = if remove_game {
        GameTracking::RemoveGame
    } else {
        GameTracking::KeepTracked
    };
    let remote = remote_for_upload(&config);
    let result = purge_game_backups(&mut config, &id, tracking, remote);
    loaded.save(ctx, &config)?;
    let outcome = result?;

    match output {
        Output::Json => print_json(&serde_json::json!({ "deleted_backup": outcome }))?,
        Output::Text => {
            outln!(
                "Deleted all backups for '{}' ({} safety zip(s), {} trial log(s)). Repository: {} KB -> {} KB.",
                outcome.game_name,
                outcome.safety_backups_deleted,
                outcome.trials_deleted,
                outcome.repository_bytes_before / 1024,
                outcome.repository_bytes_after / 1024,
            );
            if outcome.removed_from_config {
                outln!(
                    "Removed '{}' from the tracked games list.",
                    outcome.game_name
                );
            }
            outln!("Live save files on disk were not touched.");
            match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => outln!("The cloud copy was updated."),
                (Some(false), Some(err)) => {
                    outln!(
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
