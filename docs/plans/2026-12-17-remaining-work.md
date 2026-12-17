# Remaining work after hardening phases 0-3 (2026-12-17)

> **Status 2026-12-17, end of day:** section 1 (phase 3 close-off), the guard before phase 4, and
> phases 4, 5 and 6 are done in the working tree on top of `3315d03`, uncommitted. 717 tests pass,
> clippy is clean on Linux, Windows and macOS, and all 30 repro tests pass. Still open: the hand
> checks in section 1, the deferred items listed in the phase 5 and 6 reports, and section 4
> (cleanup and features, phases 7-9).

Replaces the open parts of `2026-12-17-hardening-and-simplification.md`. Phases 0-3 are in the
working tree on top of `e2631fd`, **uncommitted**; 543 tests pass.

**Recommendation:** commit phases 0-3 once step 1 is done, then do phase 4. Hold 1.0.0 until
phases 1-4 are in and the hand checks are done.

Evidence: **R** reproduced (test `hNN` in `2026-12-17-hardening-repro.rs.txt`), **C** confirmed by
reading, **A** traced only: write its failing test first; if it is not a bug, prove that instead.

Details per finding: `2026-12-17-audit-storage-git.md` (phase 4), `-audit-gui.md` (phase 5),
`-audit-detection-retroarch.md` (phase 6), `-audit-cli-config.md`. Some findings there are fixed.

## 1. First: close off phase 3

Its tests pass, but nobody has reviewed the code yet.

| Item | What to do |
|---|---|
| Review | `src/config/edits.rs`, job-end merge in `src/app/mod.rs`, `src/instance.rs`, `src/remote_guard.rs`, `src/cli/commands.rs` |
| Known gap | `save_config` in `src/app/mod.rs` writes the whole in-memory config, so it can undo what a command-line job just saved. Use `ConfigStore::update` with `ConfigEdits` |
| Check by hand | Close the window during a job; job crash message; newer settings file; public repository and "Restore All" dialogs; pasting a token on Linux |
| Only testable elsewhere | Windows and macOS tests, GitHub workflows, the real GitHub API, the appimagetool 1.9.1 download |

## 2. Already there to build on

`LiveFiles`, `LiveOverwrite` with its journal and recovery, `JobLock`, `ConfigEdits`,
`ConfigStore::update`, `CommandSpec`, `SAVE_ATTRIBUTES`. Still to build: `publish_head` (phase 4),
`HostDirs` (phase 6), `AppConfig::game/game_mut` (phase 7).

`publish_head(repo, NewHead { tree, parents, message, replaces })` builds the whole commit, marker
included, and only then moves the branch. `HostDirs` resolves home, config, data and documents
folders once at startup; today 56 `env::var` / `dirs::` reads sit in 17 files.

## 3. Fixes still open

**Before phase 4:** the repository folder is editable in Cloud settings, and SaveVault commits with
`git add -f`. Refuse a folder that is a git repository SaveVault did not make. Without this, phase 4's
"reset the tree when a pass opens" could wipe someone's own project, and secrets in ignored files
could be pushed.

### Phase 4: history and sync between PCs

| Evidence | Problem | Fix |
|---|---|---|
| R `h12` | An edited label never reaches the other PC | Newest `created_at` wins |
| R `h13` | A deleted profile stays on the other PC | `deleted_at` tombstones in the catalog |
| R (git) | `save[1].dat` is treated as a pattern, so `save1.dat` is removed too | `--literal-pathspecs` on those calls |
| R (git) | With a damaged `.git`, git uses a parent repository, such as a dotfiles one | Pass `--git-dir` and `--work-tree` |
| C | If switching to compacted history fails halfway, older cloud saves can replace newer ones here | `publish_head` |
| A | Stopping mid-merge or mid-rewrite can revert other PCs or undo a deletion | `publish_head`; reset the tree when a pass opens |
| A | Two PCs that each rewrite history are not told apart | `rewrite_id` beside the generation |
| A | Following another PC's compaction drops this PC's unsent snapshots | Replay them, or write a bundle first |
| A | Inspecting a second shared repository mixes it with the first | One cache folder per URL, never merged |
| A | Snapshots are not flushed to disk; an expired token can open a dialog and hang | `core.fsync=all`, empty `GIT_ASKPASS`, a deadline on remote calls |

### Phase 5: GUI robustness
All A unless noted. Label save and profile rename write to the repository outside the job lock. The
save-folder and exclude fields drop typed text. Cloud settings save and run git on every keystroke. A
refused job is dropped silently. The watcher can stop unnoticed. The editor overwrites unsaved text,
or a save the game has changed since. Timeline loading blocks the window.

### Phase 6: detection and RetroArch

| Evidence | Problem | Fix |
|---|---|---|
| R `h15` | A `.ludusavi.yaml` shipped with a game or mod can name any folder, such as `~/.ssh`. It gets 97% confidence, enough to be backed up and pushed automatically | Reject absolute paths and `..`; outside the game or its prefix, only suggest |
| R `h16` | A rescan turns "Protect this game" back on | Enable only games that were placeholders |
| R `h17` | "Дота 2" and "Герои 2" both get the id `2`, and the second disappears | Add a hash when non-ASCII letters are dropped; alias existing ids |
| C | An unreadable RetroArch `.cfg` or playlist is replaced with a nearly empty one | Only "not found" means absent |
| A | Heroic and Epic games can be listed twice; a corrupt database is kept for 7 days; launcher read errors are never logged | Read manifests first; atomic write and re-download; one `read_launcher_text` that warns |

Leave `compute_right_stick` and the `black_ps2` preset alone: long, but calibrated in-game.

## 4. Cleanup and features (after the fixes)

### Phase 7: remove duplication (no behaviour change)

| Today | Replacement |
|---|---|
| 99 "find game by id" lookups | `config.game(&id)` |
| Four `sync_*` wrappers | `SyncRequest::for_games(&ids).labelled(..).with_remote(..).run(config)` |
| Push-and-report in compact, delete and purge, plus a variant in remove | `upload_history(..) -> UploadOutcome::{NotConfigured, Uploaded, Failed}` |
| Fetch and integrate, four places | `integrate_cloud_history(..)` |
| Commit remapping, twice | `remap_after_rewrite` |
| About 270 lines of save guessing in `providers.rs` repeating `detect/heuristics.rs` | Delete; launchers stop returning `save_dir` |
| Argument loops in six CLI functions | `ParsedArgs::parse(spec, args)`, on the new `CommandSpec` |
| 8 centred dialogs, 8 path rows, 7 notice frames, 5 selectable cards | `ModalDialog`, `PathRow`, `notice_frame`, `SelectableCard` in `src/ui/` |

A `Launcher` trait is not worth it: it replaces about 40 lines with 14 impls.

**Delete (no callers, rechecked after phase 3):** `sync_multiple_games_with_progress`, `list_commits_for_game_path`, `default_label_for_kind`,
`merge_discovered_games`, `git_available`, `pull_from_remote`, `newest_live_save_mtime`,
`is_editable`, `update_from_profile`. Check first, they are still mentioned elsewhere: four `ui` helpers
(`muted_caption`, `section_title`, `glass_frame_1`, `paint_ambient_backdrop`).

### Phase 8: split what is too deep, rename what is unclear

```text
src/sync/     layout, live_files, fingerprint, health, linked_stores, catalog, store, restore,
              overwrite, pass, upload, history_edit, storage_stats        (was sync_engine.rs, 5,129 lines)
src/git/      command, commit, integrate, publish, rewrite, read, stats   (was git_ops.rs, 3,286)
src/app/      mod, config_doc, jobs/, background, loaders, selection, chrome, dialogs/
                                                                          (was app/mod.rs, 4,650)
src/bin/retroarch_mkb_bridge/  main, bridge, evdev                        (drops the #[path] includes)
```
`SaveVaultApp` has 116 fields. They move into `ConfigDoc`, `JobRunner`, `GameDetailState`,
`ActiveDialog` and `BackgroundLoad<T>`.

| Function | Becomes |
|---|---|
| `purge_game_backups` | `ensure_folder_not_shared`, `purge_git_history`, `delete_local_backups`, `reset_or_untrack_game` |
| `delete_snapshot` | `resolve_snapshot`, `rewrite_without_snapshot`, `rebaseline_games_sharing_profile` |
| `mirror_root` | `prepare_large_file_policy`, `store_live_file`, `remove_stale_stored_files` |
| `live_matches_mirror`, `preview_restore` | shared `compare_stored_file(stored, live) -> FileMatch` |
| `reason_to_skip` | pure `skip_reason(game, &context)`; `refresh_registry_export` on its own |
| `compact_history`, `delete_snapshot_from_history`, `purge_path_from_history` | `select_compaction_base`, `write_history_bundle`, shared `rewrite_history(commits, edit)` |
| `load_config_inner` | `read_config_file`, `standardize_config_values`, `attach_secrets`, `persist_migration` |
| `merge_scan_results` | `refresh_install_facts`, `locate_waiting_game`, `add_new_game` |
| `guess_save_dirs` | `gather_prefix_candidates`, `gather_install_candidates`, `gather_native_candidates` |
| `run_trial_start`, `run_restore`, `run_doctor` | parse, prepare, act, print; doctor returns `Vec<DoctorCheck>` |

| Name now | Proposed |
|---|---|
| `live_state` / `mirror_digest` | `fingerprint_live_saves` / `fingerprint_stored_saves` |
| `mirror_root` / `apply_mirror_to_live` | `store_live_files` / `restore_stored_profile` |
| `decide_action` (6 params) | `SyncDecision::for_game(SyncComparison { .. })` |
| `unit_for`, `unit_matches` | `active_profile_folder`, `is_active_profile_folder` |
| `keep_unchanged` | `record_already_in_sync` |
| `compact_snapshot_history_before` | `compact_history(config, SnapshotAge::Before(cutoff), remote)` |
| `end_trial_with_running` (6 params) | `end_trial(config, EndTrialRequest { .. })` |
| `push_to_remote_with_url(repo, auth, url)` | `push(repo, &RemoteAccess { auth, custom_remote })` |
| `read_history_marker`, `list_tree` (empty on failure) | same names, returning `Result` |
| `has_any_game_like_content` | `is_non_empty_folder` |
| `sync_opt_axis_scale(path, bool)` | `write_axis_scale(path, AxisScale::{Force100, RestoreUserValue})` |
| `owns_background` | `try_own_background_work` |
| `Next`, `settle`, `load` (CLI) | `StartupAction`, `settle_due_trials`, `load_config_for_update` |

### Phase 9: missing features, by user value

| Feature | Size |
|---|---|
| "Keep what is here now" for a game paused after an interrupted restore (today only restoring a snapshot releases it) | S |
| `--verify [GAME]` and a button: live files vs snapshot, plus `git fsck` | M |
| Errors that stay visible, with Retry and Details | M |
| Desktop notification for a conflict, failed backup or failed upload | M |
| "Undo" right after a restore; confirmation before deleting a profile or trial record | S |
| Cancel and real progress for long jobs | M |
| Setup without the GUI: add a game, set the remote, turn sync on | M |
| Real preview for restore and Ludusavi import (planners exist), then compaction | M |
| `--export GAME ZIP`, wider `--doctor` checks, shell completions from `CommandSpec` | S each |
| Update notice and About page; Esc/Enter in dialogs; screen-reader labels | S-M |
| Tray icon, so closing the window does not end protection after play (opt-in) | L |

## 5. Working order and gates

1. One change set per table row. Copy its `hNN` test into `tests/`, see it fail, fix it, see it pass.
   A and C items get a new failing test first.
2. Phases 7 and 8 change no test expectations. Do pure file moves separately from edits.
3. Every change set passes:
   ```bash
   cargo fmt --all -- --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked
   ```
   plus the Windows and macOS clippy check.
4. Antigravity shares this checkout: announce phase 8 in the mailbox before moving files.

**Happy flows after phase 4:** (1) two PCs: back up, edit, sync, edit a label, delete a profile;
(2) fresh PC: pull catalog, install, "Restore All"; (3) play through `--wrap`, restore, undo.

**Break-it matrix**

| Area | Try |
|---|---|
| Files | Unreadable folder, odd names, `[1]` in names, `.gitignore`, 25,000 files, a 600 MB save, a file changing during copy |
| Interruption | Kill during copy, commit, merge, history rewrite and restore; leftover `index.lock`; full disk |
| Concurrency | GUI and cron together; GUI edits during a job; closing the window mid-job |
| Remote | Offline, expired token, push refused, public repository, both PCs rewriting history |
| CLI | Closed pipe, Ctrl-C at each stage, unknown flag, missing `--config` file, config from a newer version |

## 6. How to resume

One phase at a time, each by a Sonnet subagent on extra effort, reviewed before the next one starts.
Copy the repro tests into `tests/` of a scratch copy. Still red: `h12` `h13` (phase 4) and `h15` `h16`
`h17` (phase 6). Phases 7-9 are not fixes and were not part of the request to implement all fixes.

Choices that still apply: a shipped manifest pointing outside the game is only a suggestion;
tombstones and `rewrite_id` need a catalog version bump, so all PCs must be updated together.
