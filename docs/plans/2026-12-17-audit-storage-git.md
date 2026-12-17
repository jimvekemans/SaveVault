> Read-only audit of e2631fd. Line numbers are from before phases 0-3.

# Audit: storage, git and safety modules (HEAD e2631fd)

Paths are under /home/jim/Documents/save_game_manager/src/. I changed nothing and did not use the scratch dir. Evidence is code tracing plus read-only git queries, including two `git clean -n` dry runs. CONFIRMED means the path is traced, not that I reproduced the failure. Your already-established items are left out.

## 1. HARDENING (worst first)

**H1 CONFIRMED. One failing game deletes other games' freshly copied files from the snapshot, which still reports success.**
- git_ops.rs:349 runs `git clean -fdq -- <rel>` once per pathspec. sync_engine.rs:2861 passes `profile_pathspecs`, whose second entry for the main profile is `:(exclude)<game>/@sgm_profiles` (sync_engine.rs:232).
- Git treats an exclude-only pathspec as "everything except that" (gitglossary). A dry run with `':(exclude)src'` listed target/, dist/ and docs/plans/.
- Scenario: A's new save slot is copied (still untracked), then B hits a locked file. The clean removes A's slot, the commit omits it, and A's fingerprint is recorded as uploaded. If A already had tracked files, later passes do nothing until A changes. A cloud change first triggers Download, which deletes the live slot.
- Fix: pass all pathspecs to one `clean`/`checkout`, or pass only the profile folder. Test with two games.

**H2 CONFIRMED. Undoing from the oldest safety backup deletes that backup.**
- app/mod.rs:2581-2582 calls `create_safety_backup(.., "before undo")`, then `restore_roots_zip(&zip)`. With `safety_backup_keep` zips present, safety.rs:284 `while zips.len() > keep { remove(0) }` removes the chosen zip. The undo then fails and the zip is gone.
- Names use local time (safety.rs:250), so a clock or timezone shift can also prune the newest.
- Fix: extract to staging first (as trial.rs:717 does), exempt the source zip from pruning, use UTC names.

**H3 CONFIRMED. A failed switch to compacted history rolls live saves back.**
- git_ops.rs:823-829 runs `checkout -f -B <branch> theirs`, then `carry_over_local_units(..)?`. If the second step fails (disk full, kill), HEAD is already theirs and nothing restores it. `merge_diverged_history` does abort on error.
- sync_engine.rs then "works locally": live unchanged, mirror changed, so Download puts older cloud saves over this PC's unsent ones. A safety zip exists only if enabled.
- Fix: the transactional primitive in section 2.

**H4 CONFIRMED. Dying mid-merge can revert other PCs' saves.**
- Between `merge -s ours --no-commit` (git_ops.rs:930) and the commit (936), MERGE_HEAD exists with our tree. Online passes reset it. Offline or `LocalOnly` passes (trial, profile switch) go straight to `add -A; commit`, which records their commit as merged without its files.
- The next push is a fast-forward, so other PCs download the older versions.
- Fix: call `reset_working_tree` when every pass opens, plus the primitive.

**H5 CONFIRMED. `--reinstate` writes saves into the current directory, and overwrites live saves without a backup.**
- portability.rs:356-373 uses `existing.save_dir.clone()`. For a cloud placeholder that is `""`; `create_dir_all("")` succeeds and `"".join(rel)` is relative to the CWD. It reports "Re-instated N file(s)" and leaves the game a placeholder.
- For located games it overwrites live files with no safety backup, running check or trial check. `import_game_from_external_repo` (530) has the same gap; `import_online_save` does make a backup.
- Fix: treat placeholders as not found; add one shared "prepare to overwrite live" guard.

**H6 CONFIRMED. Inspecting a second shared repository mixes it with the first.**
- app/mod.rs:2859 uses one fixed `external_repo_cache`. portability.rs:475-476 repoints origin and *merges*. With unrelated histories, games in both keep the first repo's version, and the first repo's catalog stays. Importing game X from B installs A's save.
- `pull_from_remote_with_url` (git_ops.rs:1022) also discards conflicts, so reinstating from a source into an existing repo silently skips conflicted games.
- Fix: key the cache by URL hash and `reset --hard origin/<branch>`; never merge.

**H7 CONFIRMED. A registry snapshot from Windows erases the game's keys in a Proton prefix.**
- Windows exports `<KEY>.reg`, Wine exports `user.reg.sections`, both into `@sgm_roots/registry`. After a download on Linux, registry.rs:269-271 reads the missing `.sections` with `.unwrap_or_default()`, then line 277 `retain` drops all the game's keys.
- registry.rs:240 `Err(_) => String::new()` also turns a read error into "keys deleted". The stamp is then written, so it is not retried. Line 345 does the same for any `reg export` failure.
- Fix: a missing hive export means "leave alone"; only NotFound means empty; convert or refuse the other platform's format. Use `write_file_atomically` for user.reg (287-290 has no fsync). No wineserver check exists; SUSPECTED that a running one overwrites the import.

**H8 CONFIRMED. SaveVault's own backups can exceed its own restore limits.**
- `write_roots_zip` has no limits. `restore_roots_zip` (safety.rs:390) and `put_back_origin` (trial.rs:256) enforce 20,000 entries, 512 MiB per file, 4 GiB total. One 600 MB save makes Undo and trial Revert fail every time.
- Fix: explicit `ArchiveTrust::{OwnBackup, Untrusted}`.

**H9 CONFIRMED. A trial can start without being recorded.**
- trial.rs:408-411: after the old snapshot is live, `hash_live(..)?` or `fs::write(baseline)?` can fail. The function returns Err with no revert and no `trial` set, so the next sync uploads the old save as current. A crash before the caller saves config does the same.
- `finish_history` (526) deletes origin.zip before config is saved; a crash there leaves a trial that cannot be reverted.
- Revert also empties any root missing from origin.zip (265-267), such as a folder enabled mid-trial or a drive unplugged at the start. `BackupInfo.roots` already lists what was captured; use it.
- Fix: persist the trial before touching live files, undo on any later error, delete origin.zip last.

**H10 CONFIRMED. `switch_profile` ignores whether the outgoing profile was saved.**
- profiles.rs:255 discards the `SyncOutcome`; `start_trial` (335-347) bails on `SaveFailed`. After a failed capture, progress survives only in the safety zip, if enabled.
- If `apply_mirror_to_live(..)?` (276) fails midway, config keeps the old profile and the next sync uploads mixed files into it.
- Fix: share trial's outcome check; roll back on error.

**H11 CONFIRMED. Two PCs that both rewrite history look like they never did.**
- git_ops.rs:584-590 takes the compaction path only if generations *differ*. If A deletes a snapshot offline and B deletes or compacts online, both are generation 1. The normal merge reattaches the history A deleted from and raises spurious conflicts.
- Fix: add a unique `rewrite_id` to `HistoryMarker`; compare ids, with a deterministic tie-break.

**H12 CONFIRMED. Dying mid-rewrite undoes it.**
- The branch moves at git_ops.rs:2196 (and 2330), but the generation marker is committed later (2218, 2343). A crash between them leaves rewritten history with the old generation; the next sync merges the deleted snapshots back.
- Fix: put the marker in the new tip's tree before moving the branch.

**If the push fails:** handled correctly. The generation stays higher, the next sync re-integrates from sync-base, and the lease protects unseen uploads. One gap: dying after the push but before `prune_unreachable` (458-465) leaves "permanently deleted" blobs locally, since `replace_remote` is false from then on.

**H13 CONFIRMED. Following another PC's compaction discards this PC's unsent snapshots.**
- git_ops.rs:829-835 carries over only the final state, then runs `gc --prune=now`. Ten offline snapshots, labelled ones included, become one, with no bundle. Old labels stay in config pointing nowhere.
- Fix: replay the commits with `recommit_tree` and return the remap, or write a bundle first.

**H14 CONFIRMED. Brackets in file names act as globs.**
- `git rm -f -- <paths>` (git_ops.rs:809) and checkout (795) use glob pathspecs; `git ls-files 'src/git_[o]ps.rs'` matched git_ops.rs. If the cloud deleted `save[1].dat`, our merge also removes `save1.dat`.
- Fix: `--literal-pathspecs` on those two calls only; `profile_pathspecs` needs magic.

**H15 CONFIRMED. A large file that changes size while being split is stored unrestorable.**
- chunker.rs:239 stores the earlier `stat` size but reads to EOF; line 501 then always rejects it.
- Fix: sum the chunk sizes.

**H16 CONFIRMED. Cron and the GUI take different locks.**
- instance.rs:17 uses `$XDG_RUNTIME_DIR`, else the data dir. Cron normally lacks the variable, so both run at once; `gc --prune=now` in one can drop blobs the other just added.
- `try_lock_at` also reports "cannot create file" as "busy".
- Fix: keep the lock beside the repo; return `Result<Option<File>>`.

**H17 CONFIRMED by git's discovery rules. A damaged `.git` makes git use a parent repository.**
- `git -C repo` (git_ops.rs:146) walks upward if `.git/HEAD` is invalid. With `$HOME` as a dotfiles repo, `remote set-url`, `add -A` and `reset --hard` hit the dotfiles.
- Fix: pass `--git-dir` and `--work-tree`.

**H18 CONFIRMED settings gap. Snapshots are not flushed to disk.**
- `git_command` sets no `core.fsync`; git's default excludes loose objects. Config *is* fsynced, so after power loss it can claim a snapshot git lost.
- Fix: `-c core.fsync=all`.

**H19 CONFIRMED gap. An expired token can hang a job on a dialog.**
- `GIT_TERMINAL_PROMPT=0` does not disable `SSH_ASKPASS`/`core.askPass`, and `run_git_checked` has no timeout.
- Fix: set `GIT_ASKPASS=""`; add a deadline for remote calls.

**Smaller, CONFIRMED**
- save_editor.rs:246: no check that the file changed since loading, so it can overwrite the game's newer save. The second save overwrites the original `.sgm.bak`.
- `format_json_content` sorts keys and drops duplicates (no `preserve_order`).
- `BUILTIN_EXCLUDES` omits `*.sgm_restore_tmp` and `*.sgm_tmp`, so crash leftovers get synced as saves.
- registry.rs:199 `text[..prefix.len()]` panics on a non-ASCII key split mid-character; use `.get(..)`.
- profiles.rs:199: a snapshot with no files silently creates an empty profile.

game_version.rs: no hardening bug found.

## 2. DUPLICATION / SIMPLIFICATION

- **Branch moves** (fixes H3, H4, H12): git_ops.rs 823, 930, 2195, 2329 → `publish_head(repo, NewHead { tree, parents, message, replaces })`. Build in a temp index (`build_tree_with_scope_replaced` already does), commit-tree, then one `reset --hard`.
- `compact_history`'s tail (2328-2353) is a drifted copy of `finalize_history_rewrite`: no clean, sync-base ref not deleted. Keep the latter.
- Hand-rolled git pipes: git_ops.rs 1189, 1453, 2522; sync_engine.rs:536 → `run_git_with_input(cmd, write_input, read_output)`.
- `chunker::reassemble_or_copy_dir` is a weaker `restore_root_files_from` (sync_engine.rs:1978), used only by portability. Delete it.
- `"…\n\nMachine: {}"`: git_ops.rs 860, 880, 1001, 2216, 2346; profiles.rs:126; sync_engine.rs 1509, 1582 → `commit_message(subject, machine)`. Trailer and log parsing is also copied in `commit_summary` (sync_engine.rs:3187).
- `safety_root`, `trials_root`, `history_backup_dir` share one body → `data_sibling_dir(config, name)`. Game-folder sanitising is at safety.rs:151 and trial.rs:107.
- `BackupInfo` is built at safety.rs:252, trial.rs:272, app/mod.rs:2599 → `BackupInfo::for_game`.
- GameEntry upsert at portability.rs 382, 538, 595 → `update_or_create_game`.
- `is_reserved` (profiles.rs:51) equals `is_reserved_name` (sync_engine.rs:242).
- chunker.rs:421-428 repeats `resolve_symlink_target`. Wow6432 logic is at registry.rs 189 and 299; the stamp at 427 and 461.
- Archive extension checks at safety.rs 533, 584, 603 → `ArchiveKind::from_path`. Zip open plus limit check at 399 and 478.
- Dead (no callers): `git_available`, `pull_from_remote`, `is_editable`, `newest_live_save_mtime`. Tests only: `observe_installed_version`, `read_backup_info`. `push_to_remote` and `fetch_remote` serve only `--check-git`. `let _ = &lower_name` with its computation (portability.rs:646-653) is leftover. The doc line at git_ops.rs:339 belongs to another function.

## 3. TOO LONG / TOO DEEP

- `history_stats_by_prefix` (git_ops.rs:1129, 154 lines): `PrefixMatcher::new(prefixes)`, `gather_blob_sizes(repo, oids)`, `count_commits_by_prefix(repo, &matcher)`.
- `compact_history` (2232, 130 lines): `select_compaction_base(repo, cutoff)`, `write_history_bundle(repo, dir)`, `replay_commits(repo, &plan) -> Remap`, `publish_head`.
- `delete_snapshot_from_history` (2674, five levels): move 2717-2736 to `inherits_deleted_state(commit, &affected, &mut ScopeCache)`. Share its loop with `purge_path_from_history` via `rewrite_history(repo, commits, |c| -> ScopeEdit)`.
- `extract_path_at` (1529): `spawn_archive(..)`, `unpack_entries(reader, prefix, dst)`.
- `init_or_open_local_repo` (244): `create_repo`, `ensure_identity`, `ensure_attributes`, `update_or_create_origin`.
- `reinstate_full_structure` (portability.rs:326, 134 lines): `resolve_target_dir`, `restore_game`, `merge_labels`, `merge_checkpoints`.
- `start_trial` (trial.rs:289, 135 lines): `check_can_start`, `capture_current_saves`, `write_origin_backup`, `apply_snapshot_or_undo`.
- `create_profile` (133): one function per `ProfileStart` arm.

## 4. NAMES / SIGNATURES

- `push_to_remote_with_url(repo, auth, Option<&str>)`, and fetch/pull → `push(repo, &RemoteAccess { auth, custom_remote })`; drop the wrappers.
- `integrate_remote(repo, "import")` → `machine: &MachineName`; "import" is not a machine.
- `IntegrationSides { head, theirs: &str }`, `diff_name_status(from, to: &str)`, `checkout_path_at_commit(.., &str, ..)` → use the existing `Revision`.
- `diff_name_status -> Vec<(char, String)>` → `Vec<PathChange { kind, path }>`; `RawCommit.author: (String, String, String)` → `Signature { name, email, date }`.
- `emit_or_collapse(.., changed_in_rewrite: bool)` → `TreeEdit::{Edited, Untouched}`.
- `discard_uncommitted_under(repo, paths)` → `discard_profile_changes(repo, &ProfilePathspecs) -> Result<()>`; it swallows every error today.
- `read_history_marker -> HistoryMarker` → `Result<Option<HistoryMarker>>`; today a read failure means generation 0 and can choose a force push. `list_tree` likewise → `Result`.
- `checkpoint_inner(.., reason: &str)` → `record_checkpoint(.., CheckpointReason)`; `finish_history(.., outcome: &str)` → take `TrialEnd`.
- `end_trial_with_running(six params)` → `end_trial(config, EndTrialRequest { game_id, end, running, remote })`; a populated `running` set makes `RunningGuard` redundant.
- `observe_installed_version_with_roots` → `observe_installed_version`, once the test-only wrapper goes.
- `registry::supported` → `has_readable_registry`; `trial::prepare_live` → `refresh_registry_export -> Result` (it swallows errors).
- `write_roots_zip(dst, roots, &[String], &[String], info)` → `RootsArchive { dst, roots, excludes, info }`.

## Leave alone

1. `write_file_atomically`: unique temp file, fsync, Windows retry.
2. Per-game merging with conflicts kept, plus the generation and lease design; only H11 and H12 need fixing.
3. Credentials via environment, scoped to origin, scrubbed from errors; SSH batch mode and timeouts.
4. Chunk hash verification before swap-in, manifest name validation, and limits on *untrusted* archives.
5. `game_version` attribution rules, and the history-rewrite tests for multi-game and profile cases.

### Critical Files for Implementation
- /home/jim/Documents/save_game_manager/src/git_ops.rs
- /home/jim/Documents/save_game_manager/src/sync_engine.rs
- /home/jim/Documents/save_game_manager/src/safety.rs
- /home/jim/Documents/save_game_manager/src/portability.rs
- /home/jim/Documents/save_game_manager/src/trial.rs
