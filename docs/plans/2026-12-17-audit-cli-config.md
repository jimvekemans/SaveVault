> Read-only audit of e2631fd. Line numbers are from before phases 0-3.

# SaveVault audit: CLI, config, auth, logging, CI (HEAD e2631fd)

**Method**
- I built with `--locked` into `tgt-cli`. All runs were sandboxed in `/tmp/claude-1000/s/341610788217/scratchpad/run1`, which also holds my fixtures.
- `sv` below means the built CLI with HOME, SAVEVAULT_DATA_DIR and SAVEVAULT_CONFIG redirected. I also redirected XDG_RUNTIME_DIR, because the job lock lives there and would otherwise touch the real app.
- I edited nothing in the repo. The untracked `docs/plans/` appeared at 12:06 during my run and is not mine.
- CONFIRMED (run) means reproduced. CONFIRMED (traced) means read through the code only.

## 1. Hardening

**1. `--preview-file` performs the real operation, without the lock. CONFIRMED (run). Fix first.**
- Help says "Write planned config changes to FILE without mutating config.json" (cli/mod.rs:217). Only `ConfigStore` is swapped (371-381), and the lock is skipped `if flags.preview_file.is_none()` (407).
- `sv --restore alpha <old> --preview-file plan.json` exited 0. The live save changed from `v3-live-unsaved` to `v1`, and a `Rollback` commit was made.
- `sv --delete-backup beta --remove --preview-file p` really erased Beta's history.
- `sv --sync-all --preview-file p` really committed (11 -> 12).
- Config bookkeeping is then discarded, so repo and config disagree.
- Fix: reject the flag (exit 2) on everything except `--scan`, `--detect` and the config-only commands.

**2. A closed stdout aborts the backup and exits 0. CONFIRMED (run).**
- Command: `echo new > saves/alpha/slot.sav; { sleep 0.3; sv --sync-all; echo "rc=$?" >&2; } | true`
- Output: `rc=0`, commits 12 -> 12, no log entry. Control run without the pipe: rc=0, commits 12 -> 13, "saved Alpha".
- Path: `Output::progress` `println!` (mod.rs:152) panics on EPIPE. The hook in main.rs:62-63, `if info.to_string().contains("Broken pipe") { std::process::exit(0) }`, then kills the process before the snapshot.
- `--restore` with a closed stdout also exits 0 without restoring.
- A failing command with stderr closed (`sv --history nosuch 2>&1 | true`) returns 0 instead of 1.
- Fix: use `writeln!` and ignore EPIPE, so output never ends the work. Remove the hook.

**3. The lock splits when XDG_RUNTIME_DIR is unset, as cron typically leaves it. CONFIRMED (run).**
- instance.rs:18: `dirs::runtime_dir().unwrap_or_else(default_data_dir)`.
- With the lock held under XDG_RUNTIME_DIR, a same-env CLI waited. The same command without that variable wrote config.json immediately and created a second lock file in the data dir.
- This breaks the promise at mod.rs:1128 that "a CLI run (cron, a launcher wrapper) can never work on the repository at the same time".
- Fix: always lock inside the data dir.

**4. Ctrl-C is ignored once a command starts, and it cancels the after-play backup. CONFIRMED (run).**
- `check_interrupted` has one caller, the `job_lock` wait loop (mod.rs:1135).
- `--check-git` was still running 15 s after two SIGINTs sent to SaveVault only. Ctrl-C to the whole process group returned 1, not the documented 130.
- With `--wrap alpha -- game.sh`, Ctrl-C ended the game. The sticky flag then made both later `job_lock()` calls fail: "SaveVault (after play): Interrupted by SIGINT". Progress was not snapshotted (6 -> 6 commits), and a due trial revert would be skipped too.
- Fix: clear the flag after the child exits; check it between games in the sync loop; map a child killed by SIGINT to 130.

**5. Settings changed while a CLI job runs are lost. CONFIRMED (run, with a script standing in for the GUI's write).**
- `run_sync` loads once (sync.rs:89) and saves the whole struct at the end (116).
- GUI `persist_config` (app/mod.rs:1108) saves without the lock or a reload.
- I set `safety_backup_keep` to 42 during a `--sync-all`; afterwards it was 10 again, and a new favourite was gone.
- The GUI already merges its own jobs (`merge_job_config`, app/mod.rs:1527). Fix: move that merge into `ConfigStore` as `update(path, |cfg| ...)` and use it in both.

**6. A config from a newer version is silently stripped. CONFIRMED (run).**
- config.rs:400 only handles `<`.
- With `schema_version: 99` plus unknown keys, `--label-steam-account` exited 0, dropped the unknown keys, kept 99, and wrote no backup.
- A newer enum value (`"Merge"`) fails to parse instead. The GUI path then archives the config and starts with defaults (682-697, traced).
- Fix: refuse to write a newer schema with a typed `ConfigError::NewerSchema`, and never archive it.
- SUSPECTED: the shared `RepoMetadataManifest` has the same gap, since grep finds no check of its `version`. Two versions syncing one repo would settle it.

**7. Lost credentials degrade to local-only with exit 0. CONFIRMED (run).**
- With `sync_enabled: true` and no token, `--sync-all` printed a normal summary and exited 0. `--doctor` said "healthy".
- `remote_mode()` returns `LocalOnly` (models.rs:1618).
- A corrupt secrets.json fails only once: it is archived, and the next run proceeds.
- An unreadable file (mode 000) is treated as corrupt and renamed away, because `.ok()` discards the I/O error (config.rs:572-574).
- Fix: return exit 3 when sync is on but no remote is usable, and archive only on parse errors.

**8. Extra and unknown arguments are accepted. CONFIRMED (run, all exit 0).**
- `--status --bogus`, `--sync-all extra junk`, `--sync alpha beta`, `--compact-history 90 --dry-run` (which runs for real).
- `--label-steam-account 111 My Label` stores "My".
- `--trial-end alpha --kepe` reverts instead of keeping (trial.rs:273). The trial's files do survive in a `before-reverting-trial` zip.

**9. A mistyped `--config` silently uses defaults. CONFIRMED (run).** `--config typo.json --sync-all` printed "No games due for sync." and exited 0. A missing file should be an error when the path source is `CliFlag` or `EnvVar`.

**10. Read commands can rewrite config.json without the lock. CONFIRMED (run).** `--history`, `--profiles` and `--trial-status` use the migrating `load()`. With schema 2 each rewrote the file. Use `load_read_only`, as `--status` does. `--update-db` and `--import-db` also write unlocked, through a fixed temp name (detect/db.rs:465).

**11. GitHub repository setup. CONFIRMED (traced).**
- auth.rs:239 `Ok(_) => AlreadyExists` never checks `private`, so saves can be pushed to a public repo.
- On 404 it creates the repo under the *token's* account (250) but returns a URL built from the typed `owner`, and discards the response (261). A typo or an organisation name reports "Created" with a URL that does not exist.

**12. The 30 s timeout covers the whole download (net.rs:9).** ureq documents it as running to the end of the body. The README gives the database as about 18 MB, so links under roughly 5 Mbit/s cannot finish. Traced, not timed.

**13. GUI diagnostics are dropped. CONFIRMED (traced).** `log::init` has one caller (mod.rs:363), after the GUI branch returns (353-357). Config warnings such as "Failed to persist migrated configuration" go nowhere. Troubleshooting help names only `savevault.jsonl`, while the GUI writes `savevault.log`.

**14. Smaller items**
- Every config error prints its cause twice (run): `{source}` in the text plus `#[source]` under `{0:#}` (config.rs:91-102, files.rs:11-48, mod.rs:46).
- `save_config` writes the stripped config before secrets.json (707-719). If the second write fails during migration, the token is gone, because the backup is redacted (traced). Swap the order.
- `strip_http_url_credentials` returns the password as a plain `String` (config.rs:226).

**15. Release and CI. CONFIRMED (read).**
- `appimagetool` is downloaded from the moving `continuous` tag with no checksum and then executed (build_appimage.sh:320-331). Git and MinGit are pinned.
- `publish` needs only the three package jobs (release.yml:140), and ci.yml does not run on tags, so a tag with failing tests still ships.
- No `--locked` anywhere: ci.yml:30,32; build_appimage.sh:92; build_macos.sh:86; build_windows.ps1:48.
- `rustup update stable` floats, and actions are pinned by tag, not SHA.
- No SHA256SUMS or attestation is published (release.yml:178). No cargo audit/deny, no dependabot.
- The tag is never compared with the Cargo.toml version, though the notes use one and the filenames use the other.

## 2. CLI contract

- **Tests:** `every_flag_is_in_help` scans source literals, which is a good idea, but it uses `HELP.contains`. `--sync`, `--version` and `--profile` therefore pass via `--sync-all`, `--versions` and `--profiles`.
- **Level 2 help:** nothing checks `command_help` against each command's flags. `DOCUMENTED_COMMANDS` is a hand list with `--trial-end` chained on (1170, 1296), so a new command can ship without level 2.
- **`--json`** is a global promise (222) but is silently ignored (text, exit 0) by `--profiles`, `--switch-profile`, `--label-steam-account`, `--check-git` and `--version` (run). By dispatch, also `--scan`, `--detect`, `--protect`, `--steam-accounts`, `--launch`, `--update-db`, `--import-db`, `--pull`, `--reinstate` and `--new-profile`.
- **`--on-error`** is accepted everywhere and used only by `--sync*`; `--wrap` ignores it.
- **Env:** `RUST_LOG` is in `help env` but not in `--help`, and no test covers it.
- **Config keys:** of 33 `AppConfig` and 37 `GameEntry` fields, `help config` documents three. No test.
- **README drift:**
  - Missing flags: `--config`, `--doctor`, `--explain-config`, `--delete-snapshot`, `--delete-backup`, `--remove`, `--preview-file`, `--on-error`, `--verbose`, `--log-format`, `--no-color`.
  - Missing `SAVEVAULT_CONFIG` and exit code 130.
  - Says 198 tests (there are 334), and log rotation "at 2 MB on startup" (it is 5 MB, on write).
  - Lists `src/app/games.rs`, `settings.rs` and others that now live under `app/views/`.
- **Preview:** it is an adapter swap, but only for config.
  - Working: `--scan`, `--detect` and config-only commands. The plan lists only game ids, so a label or version change is invisible in it.
  - No preview: `--restore`, `--delete-snapshot`, `--delete-backup`, `--compact-history`, `--sync*`, `--wrap`, `--new-profile`, `--switch-profile`, `--reinstate`, `--pull`, `--import-ludusavi`, `--trial-start`, `--trial-end`.
  - `preview_restore` and `plan_import` already exist, so those two are cheap.

## 3. Duplication and simplification

1. **One command table** replaces five parallel lists: dispatch (418-474), lock list (390-412), `command_help` (710), HELP rows, `DOCUMENTED_COMMANDS`. Use `CommandSpec { name, usage, flags, positionals, lock, preview, json, run }`. It closes 1.1, 1.8 and most of section 2, and keeps the hand-rolled parser.
2. **Argument loops:** history.rs:84, 337, 426; trial.rs:62; version.rs:42; plus `take_global_flags`. Replace with one `ParsedArgs::parse(spec, args)`.
3. **Find game, then `.context("game vanished")`:** 11 sites (history 38, 142, 320, 374; import 128; trial 131; scan 178; accounts 47, 65; version 80, 173). Replace with `find_game(&config, needle) -> Result<&GameEntry>`.
4. **Load, mutate, save, then `result?`:** 20 save sites in cli/. Replace with `ctx.update_config(|cfg| ...)`, which also fixes 1.5.
5. **Installed-version lookup:** history.rs:158, trial.rs:166, status.rs:70 and 243 all repeat `resolved_installed_version` (version.rs:24). The `off/auto/manual` mapping is doubled (status.rs:78, version.rs:16).
6. **Upload result text and exit code:** history.rs:253, 403, 476. The cause is `uploaded: Option<bool>` + `upload_error: Option<String>` in three structs (sync_engine.rs:1376, 3868, 4048). Use `enum UploadOutcome { NotConfigured, Uploaded, Failed(String) }`.
7. **"Game is running" guard:** five wordings (history 134, 323; import 121; trial 123, 277). Use one `ensure_game_closed(&config, &id, RunningPolicy)`.

**Dead code (no production caller, by grep)**
- My area: `AppContext::live`, `AppContext::preview_artifact`, the `context::testing` module (used nowhere, compiled into release), `Exit::code` and `Exit::Usage`, `called` in log.rs:181/222.
- Elsewhere, no caller at all: `merge_discovered_games` (providers.rs:328), `git_available` (git_ops.rs:238), `pull_from_remote` (git_ops.rs:1008), `newest_live_save_mtime` (game_version.rs:167), `is_editable` (save_editor.rs:34), `update_from_profile` (kbm/mapping.rs:254), and sync_engine.rs:845, 2251, 4218, 4226.
- Tests only: `sync_game_in_config`, `sync_multiple_games`.

**Field sprawl**
- `version_tracking` + `manual_version` are always set together (version.rs:180-190): use `VersionTracking::Manual(String)`.
- `save_dir`, `sync_selection`, `save_dir_template`, `primary_root_enabled` and `primary_steam_account_id` are a flattened `SaveRoot` that `primary_root()` rebuilds (models.rs:1268).
- `safety_backups` + `safety_backup_keep`: `SafetyBackups::{Off, Keep(u32)}`. `split_large_saves` + `chunk_size_mb`: `LargeSaves::{Whole, SplitInto(Megabytes)}`.
- `TrialSession.game_ran` + `deferred`: a phase enum. `TrialCheckpoint.reason` and `FinishedTrial.outcome` are strings with fixed values.
- All of these need a schema bump, so do 1.6 first.
- models.rs tests spell out the full `AppConfig` literal three times; use `default_config()`.

## 4. Too long, unclear names

| Function | Lines | Change |
|---|---|---|
| `run_trial_start` trial.rs:57 | 146 | `TrialStartArgs::parse`, `find_trial_snapshot`, `start_trial`, `print_trial_started` |
| `run_with_paths` mod.rs:346 | 139 | `prepare_context`, then table dispatch |
| `load_config_inner` config.rs:516 | 135 | `read_config_file`, `standardize_config_values`, `attach_secrets`, `persist_migration` |
| `run_doctor` mod.rs:910 | 131 | `gather_doctor_checks -> Vec<DoctorCheck>`, plus one renderer |
| `run_restore` history.rs:79 | 123 | `RestoreArgs::parse`, `prepare_restore`, `print_restore` |
| `take_global_flags` mod.rs:486 | 119 | one `take_value(flag)` helper for both `--x v` and `--x=v` |

Signatures:
- `load_config_inner(..) -> Result<(AppConfig, Option<ConfigError>), _>` -> `LoadedConfig { config, secrets_problem }`. Same for `load_or_archive`.
- `ensure_remote_repo_exists(owner, repo_name, token, auth)` -> `(&GitHubRepo { owner, name }, &AuthMethod)`; the GUI caller passes `cfg.auth.pat_token()` next to `&cfg.auth`.
- `strip_http_url_credentials(url) -> (String, Option<(String, String)>)` -> `RemoteParts { url, login: Option<BasicLogin { user, password: Secret }> }`.
- `generate_ssh_keypair(path, passphrase: &str)` -> `passphrase: &Secret`.
- `Next` -> `StartupAction`; `settle` -> `settle_due_trials`; `load` -> `load_config_for_update`.

## 5. Missing features

Checked by grep over src, README and REQUIREMENTS, and against the command list.

1. **`--verify` (M):** nothing runs `git fsck`. With every loose object overwritten, `--doctor` still said "healthy", exit 0 (run).
2. **Headless setup (M):** no command adds a game by folder, sets a remote or token, or turns sync on. That needs the GUI or hand-edited JSON.
3. **Doctor coverage (S):** add config-dir writability (a read-only dir reports healthy, run), sync on without credentials, disk space, lock location, database age.
4. **`--export <GAME> <ZIP>` (S):** exists only in the GUI (game_detail/mod.rs:466).
5. **Update notice (S/M):** only the AppImage carries zsync data.
6. **Audit file (S):** no per-run record of failed or not-attempted games. A `retry` command adds little, since re-running `--sync-all` is safe.
7. **Shell completions (S):** generate from the command table.
8. **Uninstall / remove data (S):** autostart, menu entry, data dir.

## Do not touch

1. Atomic writes with fsync and owner-only modes (files.rs), and the archive-don't-overwrite approach.
2. `Secret` and `RemoteUrl` redaction, credential scrubbing, and passing git credentials by environment, not arguments. I found no token leak in output or logs.
3. `--wrap` starting the game whatever the sync does, and passing on its exit code.
4. Three-level help, the source-scanning flag test (tighten the match only), and the `ConfigStore` port.
5. The release smoke tests: no system git, offline X11, pinned MinGit and git source.

**Suggested order:** 1.1, 1.2, 1.3, 1.4, 1.6, 1.5, then the command table.

