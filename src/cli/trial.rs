//! Temporary trials: `--trial-start`, `--trial-status`, `--trial-end`, plus what `--wrap` and the
//! sync commands do about a trial.

use super::sync::remote_for_upload;
use super::{
    CliError, CliResult, Exit, Loaded, Output, arg, find_game_id, load,
    load_for_update, print_json, running_game_ids,
};
use crate::context::AppContext;
use crate::detect::version::detect_installed_version_with_meta;
use crate::game_version::{
    provider_roots_for, resolve_last_snapshot_on, version_mismatch,
};
use crate::git_ops::Revision;
use crate::models::{AppConfig, GameEntry, RemoteMode, TrialRevert, VersionTracking};
use crate::sync_engine::list_snapshots;
use crate::trial::{self, RunningGuard, SettleScope, TrialEnd, TrialOptions};
use anyhow::Context;

const SNAPSHOT_SEARCH_LIMIT: usize = 1000;

fn parse_revert(value: Option<&str>) -> CliResult<TrialRevert> {
    match value {
        None | Some("manual") => Ok(TrialRevert::Manual),
        Some("game") => Ok(TrialRevert::WhenGameCloses),
        Some("app") => Ok(TrialRevert::WhenAppCloses),
        Some(other) => Err(CliError::Usage(format!(
            "--revert takes manual, game or app (not '{other}')."
        ))),
    }
}

fn revert_word(revert: TrialRevert) -> &'static str {
    match revert {
        TrialRevert::Manual => "manual",
        TrialRevert::WhenGameCloses => "game",
        TrialRevert::WhenAppCloses => "app",
    }
}

fn trial_json(game: &GameEntry) -> serde_json::Value {
    match &game.trial {
        None => serde_json::Value::Null,
        Some(t) => serde_json::json!({
            "id": t.id,
            "started_at": t.started_at,
            "snapshot": t.source_commit,
            "description": t.source_label,
            "revert": revert_word(t.revert),
            "track_changes": t.track_changes,
            "game_ran": t.game_ran,
            "deferred": t.deferred,
            "checkpoints": t.checkpoints,
        }),
    }
}

pub(super) fn run_trial_start(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let mut positional: Vec<&str> = Vec::new();
    let mut revert_opt: Option<&str> = None;
    let mut last_on: Option<&str> = None;
    let mut track_changes = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--track" => {
                track_changes = true;
                i += 1;
            }
            "--revert" => {
                let val = args.get(i + 1).map(String::as_str).ok_or_else(|| {
                    CliError::Usage(
                        "Missing value after --revert (manual, game, or app).".into(),
                    )
                })?;
                revert_opt = Some(val);
                i += 2;
            }
            "--last-on" => {
                let val = args.get(i + 1).map(String::as_str).ok_or_else(|| {
                    CliError::Usage(
                        "Missing version after --last-on. See --trial-start --help."
                            .into(),
                    )
                })?;
                last_on = Some(val);
                i += 2;
            }
            other if other.starts_with("--") => {
                return Err(CliError::Usage(format!(
                    "Unknown option for --trial-start: {other}. See --trial-start --help."
                )));
            }
            _ => {
                positional.push(&args[i]);
                i += 1;
            }
        }
    }
    let game_arg = positional.first().copied().ok_or_else(|| {
        CliError::Usage("Missing game. See --trial-start --help.".into())
    })?;
    if last_on.is_some() && positional.len() > 1 {
        return Err(CliError::Usage(
            "Pass either <SNAPSHOT> or --last-on <VERSION>, not both.".into(),
        ));
    }
    if positional.len() > 2 {
        return Err(CliError::Usage(format!(
            "Unexpected argument: {}. See --trial-start --help.",
            positional[2]
        )));
    }
    let revert = parse_revert(revert_opt)?;

    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, game_arg)?;
    if running_game_ids(&config).contains(&id) {
        return Err(anyhow::anyhow!(
            "That game is running. Close it first, then start the trial."
        )
        .into());
    }
    let game = config
        .games
        .iter()
        .find(|g| g.id == id)
        .context("game vanished")?
        .clone();
    let snapshots =
        list_snapshots(&config, &id, &game.active_profile, SNAPSHOT_SEARCH_LIMIT)?;
    let commit = match last_on {
        Some(ver) => {
            let rev = resolve_last_snapshot_on(&config, &id, &game.active_profile, ver)
                .map_err(|err| CliError::Usage(format!("{err:#}")))?;
            snapshots
                .into_iter()
                .find(|c| {
                    c.commit_hash == rev.as_str()
                        || c.commit_hash.starts_with(rev.as_str())
                })
                .with_context(|| {
                    format!("No snapshot '{}' in the active profile.", rev.as_str())
                })?
        }
        None => {
            let wanted = positional.get(1).copied().ok_or_else(|| {
                CliError::Usage(
                    "Missing snapshot id (or pass --last-on <VERSION>). See --trial-start --help."
                        .into(),
                )
            })?;
            snapshots
                .into_iter()
                .find(|c| c.commit_hash.starts_with(wanted) || c.short_hash == wanted)
                .with_context(|| {
                    format!(
                        "No snapshot '{wanted}' in the active profile. See --history."
                    )
                })?
        }
    };
    let installed = if game.version_tracking == VersionTracking::Off {
        None
    } else {
        let roots = provider_roots_for(&config, game.provider);
        detect_installed_version_with_meta(&game, &roots)
            .map(|d| d.version)
            .or_else(|| game.version_state.installed.clone())
    };
    let mismatch = version_mismatch(commit.game_version.as_ref(), installed.as_ref());
    if output == Output::Text
        && let Some(m) = &mismatch
    {
        outln!("Warning: {}", m.summary());
    }
    let opts = TrialOptions {
        revert,
        track_changes,
        source_label: trial::describe_commit(&commit),
    };
    let result =
        trial::start_trial(&mut config, &id, &Revision::new(&commit.commit_hash), opts);
    loaded.save(ctx, &config)?;
    let files = result?;
    match output {
        Output::Json => print_json(&serde_json::json!({
            "files_put_in_place": files,
            "version_warning": mismatch.as_ref().map(|m| m.summary()),
            "trial": config.games.iter().find(|g| g.id == id).map(trial_json),
        }))?,
        Output::Text => outln!(
            "Using {} temporarily ({files} file(s) put in place). It goes back {}. Your own saves were backed up first.",
            trial::describe_commit(&commit),
            revert.display_name()
        ),
    }
    Ok(Exit::Success)
}

pub(super) fn print_trial_status(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let (_, config) = load(ctx)?;
    let running = running_game_ids(&config);
    let games: Vec<&GameEntry> = match args.get(1) {
        Some(needle) => {
            let id = find_game_id(&config, needle)?;
            config.games.iter().filter(|g| g.id == id).collect()
        }
        None => config.games.iter().filter(|g| g.trial.is_some()).collect(),
    };
    if output == Output::Json {
        let list: Vec<serde_json::Value> = games
            .iter()
            .map(|g| serde_json::json!({ "game": g.id, "running": running.contains(&g.id), "trial": trial_json(g) }))
            .collect();
        print_json(&serde_json::json!({ "trials": list }))?;
        return Ok(Exit::Success);
    }
    if games.iter().all(|g| g.trial.is_none()) {
        outln!("No game is using a save temporarily.");
        return Ok(Exit::Success);
    }
    for game in games {
        let Some(t) = &game.trial else { continue };
        outln!("{} - using {}", game.name, t.source_label);
        outln!(
            "  started {} · goes back {}{}{}",
            t.started_at.format("%Y-%m-%d %H:%M UTC"),
            t.revert.display_name(),
            if t.deferred {
                " · at the next launch"
            } else {
                ""
            },
            if running.contains(&game.id) {
                " · game running"
            } else {
                ""
            }
        );
        if t.track_changes {
            for cp in &t.checkpoints {
                outln!(
                    "  checkpoint {} ({}): {} added, {} changed, {} removed",
                    cp.n,
                    cp.reason,
                    cp.added,
                    cp.changed,
                    cp.removed
                );
                for change in trial::trial_changes(&config, game, &t.id, cp.n)
                    .iter()
                    .take(50)
                {
                    outln!("    {:?} {}", change.kind, change.path);
                }
            }
        }
    }
    Ok(Exit::Success)
}

pub(super) fn run_trial_end(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let (loaded, mut config) = load_for_update(ctx)?;
    let id = find_game_id(&config, arg(args, 1, "game")?)?;
    let keep = args.iter().any(|a| a == "--keep");
    let force = args.iter().any(|a| a == "--force");
    if !force && running_game_ids(&config).contains(&id) {
        return Err(anyhow::anyhow!(
            "That game is running. Close it first (the game would overwrite the files), or pass --force."
        )
        .into());
    }
    let remote = remote_for_upload(&config);
    let end = if keep {
        TrialEnd::Keep
    } else {
        TrialEnd::Revert
    };
    let result =
        trial::end_trial(&mut config, &id, end, RunningGuard::IgnoreRunning, remote);
    loaded.save(ctx, &config)?;
    let report = result?;
    match output {
        Output::Json => print_json(&serde_json::json!({
            "kept": report.kept,
            "files_put_back": report.files,
            "notes": report.notes,
        }))?,
        Output::Text if keep => outln!(
            "Kept the saves from the trial; they were backed up as a new snapshot."
        ),
        Output::Text => outln!(
            "Reverted: {} file(s) from before the trial are back.",
            report.files
        ),
    }
    if output == Output::Text {
        for note in &report.notes {
            eprintln!("Note: {note}");
        }
    }
    Ok(Exit::Success)
}

/// Finishes trials that should already be over (SaveVault was off while they ended).
/// Used at the start of the sync commands.
pub(super) fn settle(ctx: &AppContext, loaded: &Loaded, config: &mut AppConfig) {
    if config.games.iter().all(|g| g.trial.is_none()) {
        return;
    }
    let running = running_game_ids(config);
    let scope = if crate::instance::is_locked(crate::instance::BACKGROUND_OWNER) {
        SettleScope::GameCloseOnly
    } else {
        SettleScope::IncludeAppClose
    };
    let results = trial::settle_on_startup(config, &running, scope);
    for (id, result) in &results {
        match result {
            Ok(_) => eprintln!("SaveVault: reverted the temporary save of {id}."),
            Err(err) => eprintln!(
                "SaveVault: could not revert the temporary save of {id}: {err:#}"
            ),
        }
    }
    if !results.is_empty() {
        let _ = loaded.save(ctx, config);
    }
}

/// After a `--wrap`ped game exited: record what it changed and, if asked, revert.
pub(super) fn after_wrapped_game(ctx: &AppContext, needle: &str) {
    let report = |err: anyhow::Error| eprintln!("SaveVault (trial): {err:#}");
    let Ok(_lock) = super::job_lock(ctx).map_err(|e| report(anyhow::anyhow!("{e}")))
    else {
        return;
    };
    let Ok((loaded, mut config)) =
        load_for_update(ctx).map_err(|e| report(anyhow::anyhow!("{e}")))
    else {
        return;
    };
    let Ok(id) = find_game_id(&config, needle).map_err(report) else {
        return;
    };
    let Some(session) = config
        .games
        .iter()
        .find(|g| g.id == id)
        .and_then(|g| g.trial.clone())
    else {
        return;
    };
    if session.revert == TrialRevert::WhenGameCloses || session.deferred {
        match trial::end_trial(
            &mut config,
            &id,
            TrialEnd::Revert,
            RunningGuard::IgnoreRunning,
            RemoteMode::LocalOnly,
        ) {
            Ok(done) => eprintln!(
                "SaveVault: the game closed; your saves from before the trial are back ({} file(s)).",
                done.files
            ),
            Err(err) => report(err),
        }
    } else {
        if let Err(err) = trial::checkpoint_trial(&mut config, &id, "game closed") {
            report(err);
        }
        if let Some(t) = config
            .games
            .iter_mut()
            .find(|g| g.id == id)
            .and_then(|g| g.trial.as_mut())
        {
            t.game_ran = true;
        }
    }
    let _ = loaded.save(ctx, &config);
}
