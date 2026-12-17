//! Snapshots and cloud sync: `--sync*`, `--wrap`, `--pull`.

use super::commands::Invocation;
use super::{
    CliError, CliResult, Exit, Output, find_game_id, interrupt, job_lock,
    load_for_update, print_json, running_game_ids,
};
use crate::context::AppContext;
use crate::game_version::{
    mark_saves_written_by_installed, observe_installed_version_with_roots,
    provider_roots_for,
};
use crate::models::{AppConfig, GameId, RemoteMode, StoreState};
use crate::remote_guard::{
    GitHubApi, RemoteCheck, RepoVisibilityApi, check_remote, gate_upload,
    public_repository_refusal,
};
use crate::sync_engine::{
    StorePause, SyncOptions, SyncOutcome, games_due_on_startup, pull_cloud_catalog,
    sync_games,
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

/// `--sync-all` and `--sync-startup`.
pub(super) fn run_sync(
    inv: &Invocation<'_>,
    selection: Selection<'_>,
) -> CliResult<Exit> {
    let (ctx, output) = (inv.ctx, inv.flags.output);
    let _lock = job_lock(ctx)?;
    let (loaded, mut config) = load_for_update(ctx)?;
    super::trial::settle(ctx, &loaded, &mut config);
    let ids = gather_game_ids(&config, selection, output)?;
    if ids.is_empty() {
        match output {
            Output::Json => print_json(&serde_json::json!({
                "needs_attention": false,
                "outcome": SyncOutcome::default(),
            }))?,
            Output::Text => outln!("No games due for sync."),
        }
        return Ok(Exit::Success);
    }
    let progress = |_level, message: &str| output.progress(message);
    if selection.store_pause() == StorePause::Ignore {
        note_paused_store(&config, &ids);
    }
    let cloud = plan_cloud(&mut config, public_repo_flag(inv));
    let stop = interrupt::requested;
    let options = SyncOptions {
        remote: cloud.remote,
        progress: Some(&progress),
        stop_requested: Some(&stop),
        running: running_game_ids(&config),
        store_pause: selection.store_pause(),
        on_error: inv.flags.on_error,
        ..Default::default()
    };
    let result = sync_games(&mut config, &ids, options);
    // State changed by the pass is kept even when a later step failed.
    loaded.save(ctx, &config)?;
    let outcome = result?;
    print_outcome(&outcome, &cloud, &config, output)?;
    if outcome.interrupted {
        return Err(CliError::Interrupted);
    }
    Ok(if needs_attention(&outcome) || cloud.needs_attention() {
        Exit::NeedsAttention
    } else {
        Exit::Success
    })
}

/// `--sync <GAME>`.
pub(super) fn run_sync_one(inv: &Invocation<'_>) -> CliResult<Exit> {
    let game = super::arg(inv.args, 1, "game")?;
    run_sync(inv, Selection::Matching(game))
}

/// What a sync command does about the cloud, and what it has to say about that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CloudPlan {
    /// Whether this run uploads and downloads: local only when the cloud cannot or must not
    /// be used.
    pub remote: RemoteMode,
    /// Cloud sync is on but there is nothing usable to sign in with.
    pub missing_sign_in: Option<String>,
    /// The GitHub repository is public and the player did not confirm that.
    pub refused_public: Option<String>,
}

impl CloudPlan {
    /// Something the player has to act on, so the run ends with exit code 3.
    fn needs_attention(&self) -> bool {
        self.missing_sign_in.is_some() || self.refused_public.is_some()
    }

    fn problem(&self) -> Option<&str> {
        self.missing_sign_in
            .as_deref()
            .or(self.refused_public.as_deref())
    }
}

/// Decides, before a pass, whether it may use the cloud (see [`CloudPlan`]). Says what it
/// finds on stderr. A public repository the command line confirms is remembered in `config`.
fn plan_cloud(config: &mut AppConfig, confirmation: PublicRepoFlag) -> CloudPlan {
    plan_cloud_with(config, confirmation, &GitHubApi::for_config(config))
}

/// The cloud mode for a command that is not a sync pass but may still upload (a restore,
/// a rewritten history, a deleted snapshot, an import): what the settings ask for, unless
/// the GitHub repository is public and the player did not confirm that. Says what it finds
/// on stderr.
pub(super) fn remote_for_upload(config: &AppConfig) -> RemoteMode {
    remote_for_upload_with(config, &GitHubApi::for_config(config))
}

pub(super) fn remote_for_upload_with(
    config: &AppConfig,
    github: &dyn RepoVisibilityApi,
) -> RemoteMode {
    let gate = gate_upload(config, config.remote_mode(), github);
    if let Some(repo) = &gate.refused {
        eprintln!("SaveVault: {}", public_repository_refusal(repo));
    }
    if let Some(warning) = &gate.warning {
        eprintln!("SaveVault: {warning}");
    }
    gate.remote
}

/// Whether `--allow-public-repo` was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PublicRepoFlag {
    Given,
    NotGiven,
}

fn public_repo_flag(inv: &Invocation<'_>) -> PublicRepoFlag {
    if inv.has_option("--allow-public-repo") {
        PublicRepoFlag::Given
    } else {
        PublicRepoFlag::NotGiven
    }
}

pub(super) fn plan_cloud_with(
    config: &mut AppConfig,
    confirmation: PublicRepoFlag,
    github: &dyn RepoVisibilityApi,
) -> CloudPlan {
    let mut plan = CloudPlan {
        remote: config.remote_mode(),
        missing_sign_in: config.missing_sign_in(),
        refused_public: None,
    };
    if let Some(problem) = &plan.missing_sign_in {
        eprintln!("SaveVault: {problem}");
    }
    if plan.remote != RemoteMode::PushAndPull {
        return plan;
    }
    match check_remote(config, github) {
        RemoteCheck::Allowed => {}
        check @ RemoteCheck::Unverified { .. } => {
            eprintln!("SaveVault: {}", check.warning().unwrap_or_default());
        }
        RemoteCheck::PublicNeedsConfirmation { repo } => {
            if confirmation == PublicRepoFlag::Given {
                eprintln!(
                    "SaveVault: uploading to the public repository {repo} because --allow-public-repo was given. Anyone can read these saves. This is remembered; make the repository private on GitHub when you can."
                );
                config.public_remote_confirmed = Some(repo.to_string());
            } else {
                let refusal = public_repository_refusal(&repo);
                eprintln!("SaveVault: {refusal}");
                plan.remote = RemoteMode::LocalOnly;
                plan.refused_public = Some(refusal);
            }
        }
    }
    plan
}

fn print_outcome(
    outcome: &SyncOutcome,
    cloud: &CloudPlan,
    config: &AppConfig,
    output: Output,
) -> Result<()> {
    if output == Output::Json {
        return print_json(&serde_json::json!({
            "needs_attention": needs_attention(outcome) || cloud.needs_attention(),
            "cloud_problem": cloud.problem(),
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
    outln!(
        "Saved: {} | restored from cloud: {} | unchanged: {} | need your choice: {} | skipped: {}",
        outcome.uploaded.len(),
        outcome.downloaded.len(),
        outcome.unchanged.len(),
        outcome.conflicts.len(),
        outcome.skipped.len()
    );
    for id in &outcome.uploaded {
        outln!("  saved      {}", name(id));
    }
    for id in &outcome.downloaded {
        outln!("  restored   {}", name(id));
    }
    for id in &outcome.conflicts {
        outln!(
            "  CONFLICT   {} (open SaveVault to choose which saves to keep)",
            name(id)
        );
    }
    for (id, why) in &outcome.skipped {
        outln!("  skipped    {} ({why})", name(id));
    }
    let why_not_run = if outcome.interrupted {
        "stopped by Ctrl-C"
    } else {
        "stopped early due to --on-error"
    };
    for id in &outcome.not_attempted {
        outln!("  not run    {} ({why_not_run})", name(id));
    }
    for id in &outcome.adopted_from_cloud {
        outln!("  new from cloud: {}", name(id));
    }
    for warning in &outcome.warnings {
        outln!("WARNING: {}", warning.message);
    }
    match (
        &outcome.committed_sha,
        outcome.pushed_to_remote,
        &outcome.push_error,
    ) {
        (_, _, Some(err)) => outln!("Cloud: {err}"),
        (_, true, None) => outln!("Cloud copy is up to date."),
        (Some(_), false, None) => outln!("Snapshot kept on this PC."),
        (None, false, None) => {}
    }
    if let Some(problem) = cloud.problem() {
        outln!("Cloud: {problem}");
    }
    Ok(())
}

pub(super) fn run_pull(ctx: &AppContext) -> CliResult<Exit> {
    let (loaded, mut config) = load_for_update(ctx)?;
    let added = pull_cloud_catalog(&mut config)?;
    loaded.save(ctx, &config)?;
    outln!(
        "{} game(s) found in the cloud that are not set up on this PC:",
        added.len()
    );
    for id in added {
        outln!("  {id}");
    }
    outln!("Run --scan after installing them to restore their saves.");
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
struct WrapSync {
    config: AppConfig,
    id: GameId,
    outcome: SyncOutcome,
    cloud: CloudPlan,
}

/// Whether a sync around play decides about the cloud itself or goes by the first one.
enum CloudChoice {
    Decide(PublicRepoFlag),
    /// After play: the cloud was settled before the game started.
    Reuse(CloudPlan),
}

/// `--wrap <GAME> -- <command...>`: bring the newest saves here, run the game, snapshot after.
///
/// Meant for a launcher's "launch options" (Steam: `save_game_manager --wrap <GAME> --
/// %command%`), so saves are current before play and protected after, without the desktop app
/// running. Nothing here may stop the game from starting: sync problems are reported and the
/// game is launched anyway.
pub(super) fn run_wrap(inv: &Invocation<'_>) -> CliResult<Exit> {
    let (ctx, output) = (inv.ctx, inv.flags.output);
    let (needle, command) = parse_wrap_args(inv.args)?;

    let before = sync_for_wrap(
        ctx,
        needle,
        WrapPhase::BeforeLaunch,
        CloudChoice::Decide(public_repo_flag(inv)),
    );
    if let Some(sync) = &before
        && !sync.outcome.conflicts.is_empty()
    {
        eprintln!(
            "SaveVault: this PC and the cloud both have new saves for this game. Nothing was overwritten; open SaveVault to choose."
        );
    }

    // A Ctrl-C during that first sync was meant for it; the game still starts.
    interrupt::forget();
    let status = std::process::Command::new(&command[0])
        .args(&command[1..])
        .status()
        .with_context(|| format!("Failed to start '{}'", command[0]))?;
    // Some launchers hand over to the real game and return at once; wait for the game itself.
    if let Some(sync) = &before {
        wait_for_game_exit(&sync.config, &sync.id, Duration::from_secs(20));
    }
    // The terminal sends Ctrl-C to the game as well. If that is what ended it, the backup
    // that follows is exactly what the player still wants.
    interrupt::forget();

    super::trial::after_wrapped_game(ctx, needle);
    let reuse = before.as_ref().map(|sync| sync.cloud.clone());
    let after = sync_for_wrap(
        ctx,
        needle,
        WrapPhase::AfterPlay,
        match reuse {
            Some(plan) => CloudChoice::Reuse(plan),
            None => CloudChoice::Decide(public_repo_flag(inv)),
        },
    );
    let attention = before.is_none()
        || after.is_none()
        || [&before, &after]
            .into_iter()
            .flatten()
            .any(|sync| needs_attention(&sync.outcome) || sync.cloud.needs_attention());
    if output == Output::Json {
        print_json(&serde_json::json!({
            "game_exit_code": status.code(),
            "needs_attention": attention,
            "cloud_problem": before.as_ref().and_then(|sync| sync.cloud.problem()),
            "before": before.as_ref().map(|sync| &sync.outcome),
            "after": after.as_ref().map(|sync| &sync.outcome),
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
    let mut game = args[1..separator]
        .iter()
        .filter(|word| *word != "--allow-public-repo");
    let needle = game
        .next()
        .filter(|_| game.next().is_none())
        .ok_or_else(|| CliError::Usage(WRAP_USAGE.into()))?;
    let command = &args[separator + 1..];
    if command.is_empty() {
        return Err(CliError::Usage(WRAP_USAGE.into()));
    }
    Ok((needle, command))
}

/// One sync around play. Problems are printed, never returned: the game starts regardless.
fn sync_for_wrap(
    ctx: &AppContext,
    needle: &str,
    phase: WrapPhase,
    cloud: CloudChoice,
) -> Option<WrapSync> {
    let report =
        |err: anyhow::Error| eprintln!("SaveVault ({}): {err:#}", phase.label());
    let lock = job_lock(ctx)
        .map_err(|e| report(anyhow::anyhow!("{e}")))
        .ok()?;
    let (loaded, mut config) = load_for_update(ctx)
        .map_err(|e| report(anyhow::anyhow!("{e}")))
        .ok()?;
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
    let cloud = match cloud {
        CloudChoice::Decide(confirmation) => plan_cloud(&mut config, confirmation),
        CloudChoice::Reuse(plan) => plan,
    };
    let progress = |_level, message: &str| eprintln!("SaveVault: {message}");
    let options = SyncOptions {
        remote: cloud.remote,
        progress: Some(&progress),
        running,
        store_pause: StorePause::Respect,
        ..Default::default()
    };
    let result = sync_games(&mut config, std::slice::from_ref(&id), options);
    let _ = loaded.save(ctx, &config);
    drop(lock);
    let outcome = result.map_err(report).ok()?;
    Some(WrapSync {
        config,
        id,
        outcome,
        cloud,
    })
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
        if interrupt::requested() {
            return; // the terminal sent Ctrl-C to the game too
        }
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

    use crate::config::default_config;
    use crate::models::{AuthMethod, Secret};
    use crate::remote_guard::{GitHubRepo, RepoVisibility};

    struct FakeGitHub(Option<RepoVisibility>);

    impl RepoVisibilityApi for FakeGitHub {
        fn visibility_of(&self, _repo: &GitHubRepo) -> RepoVisibility {
            self.0.clone().expect("GitHub must not be asked")
        }
    }

    fn syncing_to_github() -> AppConfig {
        let mut config = default_config();
        config.repo_name = "saves".into();
        config.sync_enabled = true;
        config.auth = AuthMethod::PersonalAccessToken {
            token: Secret::new("ghp_never_shown"),
            github_username: "octocat".into(),
        };
        config
    }

    #[test]
    fn a_public_repository_is_not_uploaded_to_unless_the_flag_says_so() {
        let mut config = syncing_to_github();
        let github = FakeGitHub(Some(RepoVisibility::Public));

        let refused = plan_cloud_with(&mut config, PublicRepoFlag::NotGiven, &github);

        assert_eq!(refused.remote, RemoteMode::LocalOnly);
        assert!(refused.needs_attention());
        let text = refused.problem().unwrap();
        assert!(text.contains("octocat/saves") && text.contains("--allow-public-repo"));
        assert!(!text.contains("ghp_never_shown"));
        assert_eq!(config.public_remote_confirmed, None);

        let allowed = plan_cloud_with(&mut config, PublicRepoFlag::Given, &github);

        assert_eq!(allowed.remote, RemoteMode::PushAndPull);
        assert!(!allowed.needs_attention());
        assert_eq!(
            config.public_remote_confirmed.as_deref(),
            Some("octocat/saves")
        );
    }

    #[test]
    fn a_public_repository_that_was_confirmed_before_is_used_without_the_flag() {
        let mut config = syncing_to_github();
        config.public_remote_confirmed = Some("octocat/saves".into());

        let plan = plan_cloud_with(
            &mut config,
            PublicRepoFlag::NotGiven,
            &FakeGitHub(Some(RepoVisibility::Public)),
        );

        assert_eq!(plan.remote, RemoteMode::PushAndPull);
        assert!(!plan.needs_attention());
    }

    #[test]
    fn a_restore_or_a_rewritten_history_does_not_upload_to_a_public_repository_either()
    {
        let config = syncing_to_github();

        let mode =
            remote_for_upload_with(&config, &FakeGitHub(Some(RepoVisibility::Public)));

        assert_eq!(mode, RemoteMode::LocalOnly);
        let mut confirmed = syncing_to_github();
        confirmed.public_remote_confirmed = Some("octocat/saves".into());
        assert_eq!(
            remote_for_upload_with(&confirmed, &FakeGitHub(None)),
            RemoteMode::PushAndPull,
            "a confirmed repository is not asked about again"
        );
        let mut off = syncing_to_github();
        off.sync_enabled = false;
        assert_eq!(
            remote_for_upload_with(&off, &FakeGitHub(None)),
            RemoteMode::LocalOnly
        );
    }

    #[test]
    fn a_repository_that_cannot_be_checked_is_used_not_blocked() {
        let mut config = syncing_to_github();

        let plan = plan_cloud_with(
            &mut config,
            PublicRepoFlag::NotGiven,
            &FakeGitHub(Some(RepoVisibility::Unknown("offline".into()))),
        );

        assert_eq!(plan.remote, RemoteMode::PushAndPull);
        assert!(!plan.needs_attention());
    }

    #[test]
    fn nothing_is_asked_of_github_when_sync_is_off_or_there_is_no_sign_in() {
        let nobody_to_ask = FakeGitHub(None);
        let mut off = syncing_to_github();
        off.sync_enabled = false;
        let mut signed_out = syncing_to_github();
        signed_out.auth = AuthMethod::PersonalAccessToken {
            token: Secret::default(),
            github_username: "octocat".into(),
        };

        let off_plan =
            plan_cloud_with(&mut off, PublicRepoFlag::NotGiven, &nobody_to_ask);
        let signed_out_plan =
            plan_cloud_with(&mut signed_out, PublicRepoFlag::NotGiven, &nobody_to_ask);

        assert_eq!(off_plan.remote, RemoteMode::LocalOnly);
        assert!(!off_plan.needs_attention());
        assert_eq!(signed_out_plan.remote, RemoteMode::LocalOnly);
        let problem = signed_out_plan.missing_sign_in.unwrap();
        assert!(problem.contains("no personal access token"), "{problem}");
    }

    #[test]
    fn wrap_finds_its_game_and_command_around_the_public_repo_option() {
        let args = |words: &[&str]| -> Vec<String> {
            words.iter().map(|w| w.to_string()).collect()
        };

        let plain = args(&["--wrap", "hades", "--", "run", "--force"]);
        let allowed = args(&["--wrap", "hades", "--allow-public-repo", "--", "run"]);
        let none = args(&["--wrap", "--", "run"]);
        let two = args(&["--wrap", "hades", "dota", "--", "run"]);
        let no_command = args(&["--wrap", "hades", "--"]);

        assert_eq!(parse_wrap_args(&plain).unwrap().0, "hades");
        assert_eq!(parse_wrap_args(&plain).unwrap().1, ["run", "--force"]);
        assert_eq!(parse_wrap_args(&allowed).unwrap().0, "hades");
        for refused in [&none, &two, &no_command] {
            assert!(parse_wrap_args(refused).is_err(), "{refused:?}");
        }
    }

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
