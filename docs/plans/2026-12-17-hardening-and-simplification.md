# Hardening, missing features and simplification plan (2026-12-17)

> Phases 0-3 are done. Open work moved to `2026-12-17-remaining-work.md`.

Baseline `e2631fd` (1.0.0-rc.4): fmt and clippy `-D warnings` are clean, all 334 tests pass.
Every opt-out in `DECISIONS.md` stands (sync-only, single crate, hand-rolled CLI parser).

**Recommendation:** hold 1.0.0 until phases 1-4 are in. They cover ways the app can lose a save, or
show a game as Protected when it is not.

Evidence for each item:
- **R** reproduced: test `hNN` in `2026-12-17-hardening-repro.rs.txt`, or an isolated CLI/git run
- **C** confirmed by reading the code path, not run
- **A** traced during area review, not re-checked; write its failing test before fixing it

---

## 1. Drift audit

| House rule | State | Action |
|---|---|---|
| Composition root | `AppContext` holds paths and `ConfigStore` only. About 50 `env::var` / `dirs::` reads sit in 17 files | Add `HostDirs`, phase 6 |
| Preview is an adapter swap | Only the config store is swapped; git and save files are written for real | Phase 3 |
| Batch isolation | Broken for linked stores (`h09`) and after a failed copy (`h20`) | Phase 1 |
| Errors name their cause | Many `.ok()` / `unwrap_or_default()` reads steer destructive steps | Phases 1-4, 6 |
| Functions of about 30 lines | 452 of 1,584 exceed 30; 80 exceed 80 | Phase 8 |
| Domain independent of UI | `sync_engine` calls `ui::plural` | Phase 7 |
| `thiserror` in the library | Staged opt-out | Type the new units only |

## 2. Building blocks the fixes share

Most findings are one mistake repeated in several places. These seven units fix the cause.

**`LiveFiles`** (`sync/live_files.rs`)
```rust
pub fn gather_live_files(root: &SaveRoot, filter: &PathFilter) -> LiveFiles;
pub struct LiveFiles { pub files: Vec<PathBuf>, pub unreadable: Vec<UnreadablePath> }
```
Never drops a walk error. Example: an unreadable `chars/` gives `files: [slot1.sav]`,
`unreadable: [chars/]`. Its stored copy is then kept, not deleted.

**`LiveOverwrite`** (`sync/overwrite.rs`): the only way to write or delete live saves.
```rust
let overwrite = LiveOverwrite::of(&game)
    .because(OverwriteReason::Restore)
    .while_running(&running_ids)
    .prepare(config)?;             // safety zip and journal exist from here on
overwrite.replace_with(&stored_files)?;
overwrite.finish()?;
```
- Refuses with a typed `OverwriteRefused`: `NotLocatedHere`, `GameRunning`, `TrialActive`,
  `LocationUnavailable`, `BackupFailed`.
- Writes beside the target and renames. Deletes a file only if the safety zip or the repository
  holds it.
- Used by cloud download, restore, linked stores, profile switch, undo, reinstate, shared import,
  Ludusavi import and trials.

**`publish_head`** (`git/publish.rs`): `publish_head(repo, NewHead { tree, parents, message, replaces })`
builds the whole commit, marker included, and only then moves the branch.

**`ConfigEdits`** (`config/edits.rs`): `ConfigEdits::between(&base, &edited).apply_to(&mut current)`.
It destructures `AppConfig` and `GameEntry` without `..`, so a new field does not compile until it
has a merge rule. The GUI job runner and `ConfigStore::update(path, |config| ..)` both use it.

**`CommandSpec`** (`cli/commands.rs`): one table of `name, usage, flags, positionals, lock, preview,
json, run`. Replaces five parallel lists and keeps the hand-rolled parser.

**`AppConfig::game(&id)` / `game_mut(&id)`**, returning a typed `UnknownGame`.

**`HostDirs`** (`context.rs`): home, config, data and documents folders, resolved once at startup.

---

## 3. Phases

### Phase 0: quick wins
- C: the release `publish` job does not depend on tests, and CI does not run on tags. Make it depend
  on them, build with `--locked`, pin and checksum `appimagetool`, publish `SHA256SUMS`.
- R (`cargo tree`, Linux): `eframe` is built without `clipboard`, so a token cannot be pasted and
  copied keys never leave the app. Add the feature.

### Phase 1: backups that are missing files

| Evidence | Problem | Fix |
|---|---|---|
| R `h02` `h03` | `git add -A` obeys a `.gitignore` in the save folder and the user's global ignore file. Saves are skipped; the game shows Protected | `add -A -f`, `clean -fdqx`, then check every copied file is in the commit |
| R `h20` | When one game fails, `git clean` with an exclude-only path removes other games' new files. They are reported as saved and never retried | One `clean` call with all paths, limited to the profile folder |
| R `h01` | An unreadable subfolder is committed as a deletion; the other PC deletes its copy | `LiveFiles` |
| R `h04` `h14` | `.gitattributes` in a save folder changes line endings, or hides files from restore | `.git/info/attributes`: `* -text -filter -ident -working-tree-encoding -eol -export-ignore -export-subst` (checked: it wins) |
| R `h11` | After a failed first commit the game is stored as synced and shows Protected. A leftover `index.lock` blocks all later backups | Set status only after the commit; clear an old `index.lock` while holding the job lock |
| C | A GUI sync never saves `version_checkpoints`, so pinned versions are lost (REQ-42) | `ConfigEdits` |
| A | A large file that changes while being split can never be restored | Sum the chunk sizes instead of using the earlier size |

**Upgrade:** files already missed stay missed while the fingerprint is unchanged. Add a format
version to the fingerprint so each game is compared once more.

### Phase 2: saves overwritten or deleted without a copy

| Evidence | Problem | Fix |
|---|---|---|
| R `h18` | "Restore All" / `--reinstate` overwrites newer saves with no safety zip and no confirmation | `LiveOverwrite`, confirm dialog |
| R `h19` | For a game known only from the cloud, it writes the saves into the current folder | Treat as not located; use the fallback folder |
| R `h05` `h05b` `h05c` | Restore deletes files that no backup holds: odd names, unreadable files, `.gitkeep` | `LiveOverwrite` |
| R `h06` `h07` `h08` `h10` | Linked-store sync overwrites a running game, carries on after a failed backup, copies excluded files, creates folders on an unplugged drive | `LiveOverwrite` and the normal filter |
| R `h09` | One failing linked copy stops the whole batch | Per-game skip under `OnError` |
| R `h21` | Undo from the oldest safety backup deletes that backup first | Read it before making the new one |
| R `h22` | SaveVault's own zips can exceed its restore limits (20,000 files, 512 MB per file) | `ArchiveTrust::{OwnBackup, Untrusted}` |
| A | A trial can start without being recorded; a profile switch ignores a failed capture | Save the trial before touching files; check the outcome |
| A | A registry snapshot made on Windows clears the game's keys in a Proton prefix | Missing export means "leave alone" |

### Phase 3: lost edits, locks and the command line

| Evidence | Problem | Fix |
|---|---|---|
| R (CLI) | `--preview-file` with `--restore` really restores and commits, without the lock. By the same code path, `--delete-backup` really deletes | Exit 2 unless the command's `preview` allows it |
| C | Edits made in the GUI while any job runs are overwritten: added games, save folder, excludes, "Protect this game". Closing the window kills the job | `ConfigEdits`; hold the window open until the job ends |
| A | Settings saved while a CLI job runs are lost the same way | `ConfigStore::update` |
| R (CLI) | Closed stdout (`--sync-all \| head`) stops the backup and exits 0 | Ignore `EPIPE` when printing; remove the panic hook |
| R (CLI) | Without `XDG_RUNTIME_DIR` (cron) a second lock file is used, so two jobs run at once | Lock beside the repository |
| R (CLI) | A config from a newer version loses its unknown fields on save | `ConfigError::NewerSchema`: never write, never archive |
| R (CLI) | Unknown flags and a mistyped `--config` are accepted, exit 0 | `CommandSpec` validation |
| C / A | Ctrl-C is only checked while waiting for the lock; with `--wrap` it cancels the backup after play | Check between games; clear the flag once the game exits |
| C | A crashed job only clears "busy" | Error naming the job |
| A | Sync is on but there is no usable sign-in: exit 0 and "healthy" | Exit 3 and a doctor check |
| C | An existing public GitHub repository is accepted for saves | Check `private`; refuse unless confirmed |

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

### Phase 7: remove duplication (no behaviour change)

| Today | Replacement |
|---|---|
| 91 "find game by id" lookups | `config.game(&id)` |
| Four `sync_*` wrappers | `SyncRequest::for_games(&ids).labelled(..).with_remote(..).run(config)` |
| Push-and-report in compact, delete and purge, plus a variant in remove | `upload_history(..) -> UploadOutcome::{NotConfigured, Uploaded, Failed}` |
| Fetch and integrate, four places | `integrate_cloud_history(..)` |
| Commit remapping, twice | `remap_after_rewrite` |
| Three restore walks, including `chunker::reassemble_or_copy_dir` | `gather_stored_files(repo_dir, &filter)` |
| About 270 lines of save guessing in `providers.rs` repeating `detect/heuristics.rs` | Delete; launchers stop returning `save_dir` |
| Argument loops in six CLI functions; load-change-save at 20 sites | `ParsedArgs::parse(spec, args)`; `ConfigStore::update` |
| 8 centred dialogs, 8 path rows, 7 notice frames, 5 selectable cards | `ModalDialog`, `PathRow`, `notice_frame`, `SelectableCard` in `src/ui/` |

A `Launcher` trait is not worth it: it replaces about 40 lines with 14 impls.

**Delete (no callers, checked):** `sync_multiple_games_with_progress`,
`reconcile_cross_provider_saves`, `list_commits_for_game_path`, `default_label_for_kind`,
`merge_discovered_games`, `git_available`, `pull_from_remote`, `newest_live_save_mtime`,
`is_editable`, `update_from_profile`, `startup_sync_has_run`, and four unused `ui` helpers
(`muted_caption`, `section_title`, `glass_frame_1`, `paint_ambient_backdrop`).

### Phase 8: split what is too deep, rename what is unclear

```text
src/sync/     layout, live_files, fingerprint, health, linked_stores, catalog, store, restore,
              overwrite, pass, upload, history_edit, storage_stats        (was sync_engine.rs, 4,669 lines)
src/git/      command, commit, integrate, publish, rewrite, read, stats   (was git_ops.rs, 2,852)
src/app/      mod, config_doc, jobs/, background, loaders, selection, chrome, dialogs/
                                                                          (was app/mod.rs, 4,332)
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
| `collect_root_files(root, &[..], &[..])` | `gather_live_files(root, &filter)` |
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
| "Incomplete" status listing the files that were not backed up, and why | S |
| `--verify [GAME]` and a button: live files vs snapshot, plus `git fsck` | M |
| Recovery prompt after an interrupted restore (uses the `LiveOverwrite` journal) | M |
| Errors that stay visible, with Retry and Details | M |
| Desktop notification for a conflict, failed backup or failed upload | M |
| "Undo" right after a restore; confirmation before deleting a profile or trial record | S |
| Cancel and real progress for long jobs | M |
| Setup without the GUI: add a game, set the remote, turn sync on | M |
| Real preview for restore and Ludusavi import (planners exist), then compaction | M |
| `--export GAME ZIP`, wider `--doctor` checks, shell completions from `CommandSpec` | S each |
| Update notice and About page; Esc/Enter in dialogs; screen-reader labels | S-M |
| Tray icon, so closing the window does not end protection after play (opt-in) | L |

---

## 4. Working order and gates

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

## 5. Choices to record in `DECISIONS.md`
The plan uses these unless you decide otherwise:
1. Unreadable files: keep the stored copy and show "Incomplete", rather than fail the game.
2. Shipped manifests pointing outside the game: suggest only, never enable automatically.
3. `--preview-file` on unsupported commands: refuse now, add real previews in phase 9.
4. Tombstones and `rewrite_id` need a catalog version bump. rc.4 ignores them, so update all PCs.
5. With safety backups switched off, restore still never deletes a file the repository does not hold.
