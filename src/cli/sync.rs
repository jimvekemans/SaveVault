//! Snapshots and cloud sync: `--sync*`, `--wrap`, `--pull`.

use super::{
    CliError, CliResult, Exit, Output, find_game_id, job_lock, load, print_json,
    running_game_ids,
};
use crate::context::AppContext;
use crate::game_version::{
    mark_saves_written_by_installed, observe_installed_version_with_roots,
    provider_roots_for,
};
use crate::models::{AppConfig, GameId, StoreState};
use crate::sync_engine::{
    OnError, StorePause, SyncOptions, SyncOutcome, games_due_on_startup,
    pull_cloud_catalog, sync_games,
};
use crate::watcher::{ProcessLister, probes_for, running_games};
use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Which tracked games a `--sync*` command covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Selection<'a> {
    DueOnStartup,
    AllEnabled,
    /// An id or a unique part of a game's name.
    Matching(&'a str),
}

fn gather_game_ids(
    config: &AppConfig,
    selection: Selection<'_>,
    output: Output,
) -> Result<Vec<GameId>> {
    match selection {
        Selection::DueOnStartup if !config.sync_enabled => {
            output.progress("Automatic sync is off. Turn it on in Settings first.");
            Ok(Vec::new())
        }
        Selection::DueOnStartup => Ok(games_due_on_startup(config)),
        Selection::AllEnabled => Ok(config
            .games
            .iter()
            .filter(|g| g.enabled)
            .map(|g| g.id.clone())
            .collect()),
        Selection::Matching(needle) => Ok(vec![find_game_id(config, needle)?]),
    }
}

impl Selection<'_> {
    /// A game asked for by name is backed up even when its store is turned off.
    fn store_pause(self) -> StorePause {
        match self {
            Selection::Matching(_) => StorePause::Ignore,
            Selection::DueOnStartup | Selection::AllEnabled => StorePause::Respect,
        }
    }
}

fn note_paused_store(config: &AppConfig, ids: &[GameId]) {
    for game in config.games.iter().filter(|g| ids.contains(&g.id)) {
        if config.store_state(game.provider) == StoreState::Off {
            eprintln!(
                "Note: {} is turned off in Settings; backing up {} anyway because you named it.",
                game.provider.display_name(),
                game.name
            );
        }
    }
}

/// True when the sync left something the user has to look at.
fn needs_attention(outcome: &SyncOutcome) -> bool {
    !outcome.conflicts.is_empty()
        || outcome.push_error.is_some()
        || !outcome.not_attempted.is_empty()
        || outcome.skipped.iter().any(|(_, why)| why.needs_attention())
}

pub(super) fn run_sync(
    ctx: &AppContext,
    selection: Selection<'_>,
    output: Output,
    on_error: OnError,
) -> CliResult<Exit> {
    let _lock = job_lock()?;
    let (config_path, mut config) = load(ctx)?;
    super::trial::settle(ctx, &mut config);
    let ids = gather_game_ids(&config, selection, output)?;
    if ids.is_empty() {
        match output {
            Output::Json => print_json(&serde_json::json!({
                "needs_attention": false,
                "outcome": SyncOutcome::default(),
            }))?,
            Output::Text => println!("No games due for sync."),
        }
        return Ok(Exit::Success);
    }
    let progress = |_level, message: &str| output.progress(message);
    if selection.store_pause() == StorePause::Ignore {
        note_paused_store(&config, &ids);
    }
    let options = SyncOptions {
        remote: config.remote_mode(),
        progress: Some(&progress),
        running: running_game_ids(&config),
        store_pause: selection.store_pause(),
        on_error,
        ..Default::default()
    };
    let result = sync_games(&mut config, &ids, options);
    // State changed by the pass is kept even when a later step failed.
    ctx.config_store().save(&config_path, &config)?;
    let outcome = result?;
    print_outcome(&outcome, &config, output)?;
    Ok(if needs_attention(&outcome) {
        Exit::NeedsAttention
    } else {
        Exit::Success
    })
}

fn print_outcome(
    outcome: &SyncOutcome,
    config: &AppConfig,
    output: Output,
) -> Result<()> {
    if output == Output::Json {
        return print_json(&serde_json::json!({
            "needs_attention": needs_attention(outcome),
            "outcome": outcome,
        }));
    }
    let name = |id: &GameId| {
        config
            .games
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| id.to_string())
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
        println!(
            "  CONFLICT   {} (open SaveVault to choose which saves to keep)",
            name(id)
        );
    }
    for (id, why) in &outcome.skipped {
        println!("  skipped    {} ({why})", name(id));
    }
    for id in &outcome.not_attempted {
        println!(
            "  not run    {} (stopped early due to --on-error)",
            name(id)
        );
    }
    for id in &outcome.adopted_from_cloud {
        println!("  new from cloud: {}", name(id));
    }
    for warning in &outcome.warnings {
        println!("WARNING: {}", warning.message);
    }
    match (
        &outcome.committed_sha,
        outcome.pushed_to_remote,
        &outcome.push_error,
    ) {
        (_, _, Some(err)) => println!("Cloud: {err}"),
        (_, true, None) => println!("Cloud copy is up to date."),
        (Some(_), false, None) => println!("Snapshot kept on this PC."),
        (None, false, None) => {}
    }
    Ok(())
}

pub(super) fn run_pull(ctx: &AppContext) -> CliResult<Exit> {
    let (config_path, mut config) = load(ctx)?;
    let added = pull_cloud_catalog(&mut config)?;
    ctx.config_store().save(&config_path, &config)?;
    println!(
        "{} game(s) found in the cloud that are not set up on this PC:",
        added.len()
    );
    for id in added {
        println!("  {id}");
    }
    println!("Run --scan after installing them to restore their saves.");
    Ok(Exit::Success)
}

// ---- --wrap ---------------------------------------------------------------------------

const WRAP_USAGE: &str = "Usage: --wrap <GAME> -- <command> [args...]";

/// Which end of a `--wrap` invocation is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WrapPhase {
    BeforeLaunch,
    /// After play: the game just closed, a slow-exiting process must not block its snapshot.
    AfterPlay,
}

impl WrapPhase {
    fn label(self) -> &'static str {
        match self {
            WrapPhase::BeforeLaunch => "before launch",
            WrapPhase::AfterPlay => "after play",
        }
    }
}

/// The config after a `--wrap` sync, the wrapped game's id, and what the sync did.
type WrapSync = (AppConfig, GameId, SyncOutcome);

/// `--wrap <GAME> -- <command...>`: bring the newest saves here, run the game, snapshot after.
///
/// Meant for a launcher's "launch options" (Steam: `save_game_manager --wrap <GAME> --
/// %command%`), so saves are current before play and protected after, without the desktop app
/// running. Nothing here may stop the game from starting: sync problems are reported and the
/// game is launched anyway.
pub(super) fn run_wrap(
    ctx: &AppContext,
    args: &[String],
    output: Output,
) -> CliResult<Exit> {
    let (needle, command) = parse_wrap_args(args)?;

    let before = sync_for_wrap(ctx, needle, WrapPhase::BeforeLaunch);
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
    if let Some((config, id, _)) = &before {
        wait_for_game_exit(config, id, Duration::from_secs(20));
    }

    super::trial::after_wrapped_game(ctx, needle);
    let after = sync_for_wrap(ctx, needle, WrapPhase::AfterPlay);
    let attention = before.is_none()
        || after.is_none()
        || [&before, &after]
            .into_iter()
            .flatten()
            .any(|(_, _, outcome)| needs_attention(outcome));
    if output == Output::Json {
        print_json(&serde_json::json!({
            "game_exit_code": status.code(),
            "needs_attention": attention,
            "before": before.as_ref().map(|(_, _, outcome)| outcome),
            "after": after.as_ref().map(|(_, _, outcome)| outcome),
        }))?;
    }
    Ok(match status.code() {
        Some(0) | None if attention => Exit::NeedsAttention,
        Some(code) => Exit::GameExitCode(code),
        None => Exit::GameExitCode(1),
    })
}

fn parse_wrap_args(args: &[String]) -> CliResult<(&str, &[String])> {
    let separator = args
        .iter()
        .position(|a| a == "--")
        .ok_or_else(|| CliError::Usage(WRAP_USAGE.into()))?;
    let needle = args
        .get(1)
        .filter(|_| separator == 2)
        .ok_or_else(|| CliError::Usage(WRAP_USAGE.into()))?;
    let command = &args[separator + 1..];
    if command.is_empty() {
        return Err(CliError::Usage(WRAP_USAGE.into()));
    }
    Ok((needle, command))
}

/// One sync around play. Problems are printed, never returned: the game starts regardless.
fn sync_for_wrap(ctx: &AppContext, needle: &str, phase: WrapPhase) -> Option<WrapSync> {
    let report =
        |err: anyhow::Error| eprintln!("SaveVault ({}): {err:#}", phase.label());
    let lock = job_lock()
        .map_err(|e| report(anyhow::anyhow!("{e}")))
        .ok()?;
    let (config_path, mut config) =
        load(ctx).map_err(|e| report(anyhow::anyhow!("{e}"))).ok()?;
    let id = find_game_id(&config, needle).map_err(report).ok()?;
    if phase == WrapPhase::AfterPlay
        && let Some(idx) = config.games.iter().position(|g| g.id == id)
        && config.games[idx].trial.is_none()
    {
        let roots = provider_roots_for(&config, config.games[idx].provider);
        let game = &mut config.games[idx];
        observe_installed_version_with_roots(game, &roots, chrono::Utc::now());
        mark_saves_written_by_installed(game);
    }
    let running: BTreeSet<GameId> = match phase {
        WrapPhase::BeforeLaunch => running_game_ids(&config),
        WrapPhase::AfterPlay => BTreeSet::new(),
    };
    let progress = |_level, message: &str| eprintln!("SaveVault: {message}");
    let options = SyncOptions {
        remote: config.remote_mode(),
        progress: Some(&progress),
        running,
        store_pause: StorePause::Respect,
        ..Default::default()
    };
    let result = sync_games(&mut config, std::slice::from_ref(&id), options);
    let _ = ctx.config_store().save(&config_path, &config);
    drop(lock);
    let outcome = result.map_err(report).ok()?;
    Some((config, id, outcome))
}

/// Polls until `game_id` is no longer running (two misses in a row), for launchers that start
/// the game and return at once. Gives up waiting for it to appear after `appear`.
fn wait_for_game_exit(config: &AppConfig, game_id: &GameId, appear: Duration) {
    let probes = probes_for(&config.games);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_game_ignores_store_pause_and_bulk_runs_respect_it() {
        assert_eq!(
            Selection::Matching("hades").store_pause(),
            StorePause::Ignore
        );
        assert_eq!(Selection::AllEnabled.store_pause(), StorePause::Respect);
        assert_eq!(Selection::DueOnStartup.store_pause(), StorePause::Respect);
    }
}
