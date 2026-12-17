> Read-only audit of e2631fd. Line numbers are from before phases 0-3.

# Audit: detection, launchers, RetroArch, kbm

**Method:** everything here comes from reading and tracing code. I ran no tests and wrote nothing. My own rules are strictly read-only, so I did not use the scratchpad. CONFIRMED means I followed the code path end to end, not that I reproduced it. `docs/plans/` showed up untracked during the audit; it is not mine.

## 1. HARDENING (worst first)

**H1. Rescan switches "Protect this game" back on. CONFIRMED.** `detect/mod.rs:980-986, 1035-1042`
- Code: `let waiting = existing.is_placeholder() || (!existing.save_dir.exists() && …)`, then `existing.enabled = true`.
- Scenario: a game whose save folder is known but not created yet (confidence 70) is always `waiting`, and `det.has_location()` is true. The user unticks it (`advanced.rs:51`). The next startup scan (`app/mod.rs:1021`) turns it on again.
- The same game also counts as "located" on every scan, which queues "Protecting newly found games" (`app/mod.rs:1927`).
- Fix: enable only when the game was a placeholder before this scan. Report "located" only when the path changed or now exists.

**H2. Manifest paths are not confined. CONFIRMED.** `detect/template.rs:297-307, 318-328`
- The absolute-path branch is commented "only produced by SaveVault itself", but `roots_from_db` sends manifest paths through the same function. `..` components and a bare `<home>` also pass.
- Scenario: a game or mod ships `.ludusavi.yaml` (`detect/mod.rs:162`) listing `<home>/.ssh` or `/home/x/.ssh` with `tags: [save]`. It gets confidence 97, is enabled automatically and is pushed to the git remote. I found no broad-root guard downstream.
- Fix:
  - Add `resolve_manifest_template`, which rejects absolute paths, `..` and bare shared placeholders. Keep the literal branch only in `resolve_own_template`.
  - Cap shipped-manifest hits outside the install folder or prefix below `AUTO_ENABLE_CONFIDENCE`.

**H3. An unreadable per-game RetroArch `.cfg` is replaced. CONFIRMED.** `retroarch/cfg.rs:853`
- Code: `let existing = fs::read_to_string(&cfg_path).ok();`
- Scenario: one non-UTF-8 byte, or a read error, gives `None`. With KBM on, the user's whole override is rewritten as just SaveVault's block.
- Fix: treat only `NotFound` as absent and return every other error.
- The write itself is atomic, but `write_private_atomic` forces mode 0600 and replaces a symlinked `.cfg`/`.opt` with a regular file. Use `resolve_symlink_target` plus `FileAccess::KeepExisting`, as `ludusavi_import.rs:397` does.

**H4. `--ensure-playlist` can wipe a playlist. CONFIRMED.** `retroarch/scan.rs:438-441`
- Code: `read_to_string(..).ok().and_then(parse.ok()).unwrap_or_else(new)`.
- Scenario: RetroArch's old text format, a compressed playlist or a truncated one fails to parse and is overwritten with a single item.
- Fix: create only on `NotFound`; otherwise return an error.

**H5. The same game is listed twice. CONFIRMED.** `providers.rs:1021, 1068`; defaults at `:91-100`
- `found_manifest` is reset for each root, and `FoundGames` deduplicates by id only.
- Linux: default root `~/Games/Heroic` has no manifest, so every folder in it becomes an Epic game, including GOG and Amazon games installed there.
- Windows: `C:\Program Files\Epic Games` is listed by folder name (including `Launcher`), and `Manifests` lists the same games again by title.
- Fix: read manifests from all roots first and list folders only if none was found. Drop entries with the same canonical `install_dir`, keeping the manifest-backed one.

**H6. Different games share one id and the second vanishes silently. CONFIRMED.** `providers.rs:33-46, 289`
- The hash fallback runs only when the slug is empty. "Дота 2" and "Герои 2" both become `2`, so both are `steam:2`. Two Steam apps with the same title collide too.
- Fix: when a slug has no ASCII letter but the title has non-ASCII letters, append the hash, with an alias for existing ids. At minimum, log when the dropped entry has a different `app_id`.

**H7. Repository re-instatement restores into a weak guess. CONFIRMED.** `portability.rs:342-372`
- It copies saves straight into the scanner's `save_dir`. That can be `scan_proton_prefix_save_dirs` (`providers.rs:651-691`), which returns the alphabetically first non-boilerplate folder in the prefix.
- The normal scan treats the same guess as 40% confidence and leaves the game disabled.
- Fix: use `detect_game`, and fall back to the safe folder below the auto-enable threshold.

**H8. A corrupt database cache does not heal. CONFIRMED.** `detect/db.rs:465-477, 534-547`
- The temp name is fixed (`save_locations.json.gz.tmp`) with no fsync, so GUI plus `--scan`, or a power cut, can leave a broken index.
- `have_index` checks only `is_file()`. The broken file counts as fresh for 7 days, and a manual update sends the ETag and gets a 304.
- `cli/mod.rs:1078` and `app/mod.rs:2351` hide the error with `.ok().flatten()`.
- Fix: use `files::write_file_atomically`; if loading fails, ignore the ETag and download again.
- Integrity is TLS only, and the only content check is `games.is_empty()`. Refuse an index with far fewer games than the previous one.

**H9. The area is silent. CONFIRMED.** There is no logging call in `providers.rs`, `launchers/`, `detect/` or `retroarch/`.
- A non-UTF-8, BOM-prefixed or permission-denied launcher file looks the same as "launcher not installed".
- Worst case: `RetroArchConfig::load` (`cfg.rs:153`) falls back to default folders, which are then reported at confidence 90 (`scan.rs:138`).
- `savefiles_in_content_dir` and `savestates_in_content_dir` are never read, so those users get wrong folders as well.
- Fix: one `read_launcher_text(path)` with a size cap, BOM and lossy handling, and a warning unless `NotFound`.

**H10. Bridge.** `kbm/bridge.rs`
- CONFIRMED, `:770-772` and `634-641`: losing a keyboard removes its source but not its `pressed_codes`. A Bluetooth keyboard that drops while a hotkey is held leaves it pressed. `SYN_DROPPED` is not handled either. This affects `capture_keyboard` profiles only. Fix: clear `pressed_codes` and reconcile in both cases.
- CONFIRMED, `:270, 282`: `f.contains(stem)` makes an enabled `Black` profile match `Blacklist.iso`. Fix: require the file name to start with the stem followed by a non-alphanumeric character (keeps `(Track 1).bin`).

**H11. Ludusavi import.** `ludusavi_import.rs`
- CONFIRMED, `:239`: `read_to_end` runs before the size check, so a zip bomb is fully unpacked. All files are also held in memory at once (`:379`). Fix: `.take(file.size + 1)` and stage to temp files.
- CONFIRMED, `:397`: a write failure partway through returns without naming the safety zip.
- SUSPECTED (Windows only), `:311`: a component such as `D:` survives `split_original` and replaces the root on `join`. Fix: reject `:` in components; a Windows test would settle it.

**H12. Walk limits. CONFIRMED.**
- `detect/mod.rs:74`: `.take(MEASURE_LIMIT)` counts visited entries, not matches. `<base>/*.sav` in an install with over 20,000 files can report 0 files, and the correct location loses. Fix: cap matches, set a higher visit cap, and return a `truncated` flag.
- `detect/mods.rs:46`: `find_ue_pak_mods` has a depth limit but no entry limit, and runs for every game on every scan.

**H13. Smaller items.**
- CONFIRMED: playlist `core_name` is joined into paths unchecked (`cfg.rs:204, 564`), so `../..` escapes the config folder. Use `validate_file_name`.
- CONFIRMED: `is_dlc` is never read (`providers.rs:892, 1083`), so DLC records become games.
- SUSPECTED: `find_gog_info_in_dir` (`:862`) takes the first `goggame-*.info` in directory order, so a DLC title can win. Prefer `gameId == rootGameId`. An install with DLC would settle it.
- SUSPECTED: a dead network mount in a library path blocks `exists()` and leaves the job `busy`. Test with an unreachable NFS mount.

**Checked and fine**
- There is no `EVIOCGRAB` anywhere, so no grab can be left held. The pad is destroyed by `close`, by `Drop`, or when the kernel closes the fd.
- Every `unsafe` block has a SAFETY comment.
- Symlink loops are handled, and VDF depth is bounded.
- The bridge exits with RetroArch or its owner process.

**Environment and `dirs` reads outside startup**
- In my area:
  - `providers.rs:199, 399, 405, 1315, 1320`
  - `detect/template.rs:30-34, 159, 168, 180, 558-564`
  - `retroarch/cfg.rs:72-87, 131, 134, 274-296`
  - `retroarch/launch.rs:94, 100, 255`
  - `retroarch/registry.rs:49`
  - `kbm/bridge.rs:499`
  - `bin/retroarch_mkb_bridge.rs:116`
- Reached from it: `config.rs:14, 27, 69, 73, 389` (`SAVEVAULT_DATA_DIR` is read again via `registry.rs:26`).
- Elsewhere: `autostart.rs:11-20, 118, 153, 168, 231`, `instance.rs:17`, `models.rs:378`. I excluded `src/app` from this search; `app/views/settings/stores.rs:731` is one I saw there.
- Fix: a `HostDirs { home, config, data, data_local, documents }` resolved once in `AppContext` and passed to the scanner and `PathContext`.

## 2. DUPLICATION / SIMPLIFICATION

**D1. Two generations of save guessing (biggest win).**
- `providers.rs:431-438, 557-757, 1314-1374` (about 270 lines) repeats `detect/heuristics.rs`:
  - `is_proton_boilerplate_dir` vs `is_boilerplate_dir`
  - `refine_discovered_save_dir` vs `refine_save_dir`
  - `scan_proton_prefix_save_dirs` vs `guess_save_dirs`
- `scan_installed_games` discards the result unless detection finds nothing.
- Replacement: launchers stop returning `save_dir`. That also drops an argument at about 15 call sites and the fallback at `detect/mod.rs:905-916`.
- Move first: `config.rs:484`, `portability.rs:342`, and the assertions at `tests/integration_tests.rs:479, 485, 790, 1326-1333`. This also fixes H7.

**D2. Read JSON, iterate, build.**
- 13 JSON parses and 28 `.and_then(|v| v.as_str())` chains in `providers.rs`, plus 3 parses in `detect/version.rs`.
- The same `text(key)` closure is written three times (`providers.rs:1463`, `humble.rs:75`, `retroarch/scan.rs:251`).
- Replacement: `read_launcher_json(path) -> Option<Value>` and `text(&Value, key) -> Option<&str>`. I estimate 60-80 lines saved.

**D3. One install record.** `LauncherInstall` (`launchers/mod.rs:53`) already does this for three launchers. Give it `app_id`, `library_root` and an optional `install_dir`, and let every reader return it.

**A `Launcher` trait is not worth it.** It would replace about 40 lines (`providers.rs:211-253`) with 14 impls. Keep the `match`, which the compiler checks for completeness.

**D4. Heroic settings are parsed twice per game:** `providers.rs:397-429` and `1314-1338`. D1 removes the second.

**D5. Prefix lookup exists three times, in two orders.** `normalize_prefix_dir` (`providers.rs:390`) tries `pfx` first; `drive_c_of` (`template.rs:213`) and `registry.rs:51` try the folder itself first. Keep one `WinePrefix::locate(path)`.

**D6. Small repeats.**
- `detect/mod.rs:324-328` is `sort_by_recent_files` (`:450`).
- `providers.rs:465-470` is `steamapps_dir_of`.
- Root id and label logic appears at `detect/mod.rs:810-825` and `1133-1144`.

**D7. Edition suffix lists** are in `providers.rs:15`, `db.rs:201` and `title.rs:24`. Do not merge them into `slugify_game_name`: its output is the stored game id.

**Dead outside tests (grep-verified)**
- `merge_discovered_games` (`providers.rs:328`): no callers at all
- `MouseLookState::update_from_profile` (`mapping.rs:254`): no callers at all
- `detect_installed_version` (`version.rs:121`)
- `resolve_core_for_rom` (`cfg.rs:533`)
- `default_db_dir` (`db.rs:507`)
- `ComboResolver::from_profile` and `rebuild` (`mapping.rs:602, 627`). With them go the `Move*`/`Dpad*` targets and `lx/ly/hx/hy`, roughly 65 lines. One chord test needs porting.

## 3. TOO LONG

| Function | Lines | Split |
|---|---|---|
| `input_loop` `bridge.rs:643` | 157 | `apply_control(&mut Option<ActivePad>, Control) -> Result<LoopStep>`, `ActivePad::wait_for_input(timeout)`, `ActivePad::drain_events(&mut MouseDelta) -> Result<bool>`, `TickClock::advance(now)` |
| `guess_save_dirs` `heuristics.rs:400` | 128 | `gather_prefix_candidates`, `gather_install_candidates`, `gather_native_candidates`, each `(&GameNames, &PathContext) -> Vec<Candidate>` |
| `apply_detection` `detect/mod.rs:745` | 127 | `apply_primary_root(game, &DetectedRoot, &PreviousSwitches)`, `merge_extra_save_roots`, `merge_config_roots` |
| `merge_scan_results` `detect/mod.rs:950` | 126 | `refresh_install_facts(existing, &found)`, `locate_waiting_game(existing, &det, config_roots) -> Located`, `add_new_game(config, found, &mut summary)`. Do it with H1. |
| `learn_from_session` `heuristics.rs:533` | 126 | `session_scan_roots(ctx)`, `count_changed_files(root, since)`, `rank_changed_folders` |
| `suggest_mod_sources` `mods.rs:61` | 117 | `install_mod_folders`, `load_order_files`, `mod_organizer_lists` |
| `resolve_template` `template.rs:287` | 106 | `parse_template(&str) -> Template { token, components }`, then `resolve_static` |
| `apply_kbm_profile_to_retroarch` `cfg.rs:842` | 92 | pure `render_with_override(existing, &settings) -> String` and `render_without_override(existing, &profile) -> Option<String>`, plus one writer |
| `scan_steam_paths` `providers.rs:440` | 87 | `gather_steam_library_folders(paths)`, `prepare_steam_game(manifest, &folders)` |

**`compute_right_stick` (`mapping.rs:319`, 244 lines): leave it alone.** If a split is ever wanted, move whole blocks unchanged: the non-overhaul branch (325-345) and the output curve (543-561).
- Proof: keep the old function verbatim as a `#[cfg(test)]` reference. Run both in the same binary over long seeded traces for every preset, covering overhaul on/off, invert, DPI, zero runs and reversals.
- Compare the `(i32, i32)` output and `to_bits()` of every `f64` state field on each tick.
- Do not rely on a stored hash alone, because `powf` can differ between platforms. Do not reorder arithmetic or use `mul_add`.

## 4. NAMES / SIGNATURES

- `has_any_game_like_content(dir)` → `is_non_empty_folder(dir)`. That is all it checks, and it is why any non-empty folder becomes a "game".
- `make_game_entry(provider, name, app_id, install_dir, save_dir)` → `LauncherInstall { … }.into_game_entry()`
- `RetroArchConfig::resolve_dir(…7 params, two Option<bool>)` → `resolve_dir(&FolderRule, &ContentLocation)`
- `resolve_core_for_rom_with_root(…) -> Option<(PathBuf, String, String)>` → `resolve_core(&CoreHints, rom) -> Option<ResolvedCore { library, config_folder, system }>`
- `sync_opt_axis_scale(path, force_100: bool)` → `write_axis_scale(path, AxisScale::{Force100, RestoreUserValue})`
- `binding_to_retroarch_cfg -> (bool, Option<&str>)` → `Option<RetroArchBind::{Key, MouseButton}>`
- `descend -> (PathBuf, bool)` → `Descent { path, exists }`
- `ensure_playlist_item(6 params)` → `update_or_create_playlist_item(lpl, &PlaylistItem)`
- `monitor(6 params)` → `Monitor { … }.run()`
- `score_candidate(…, dedicated_prefix: bool)` → `PrefixOwnership::{ThisGame, Shared}`
- `scan_*_paths` → `gather_*_games`, matching `launchers/`
- Misplaced doc comments: `detect/mod.rs:42`, `providers.rs:1443`

## Is src/kbm compiled twice?

**No.**
- The library's `kbm/mod.rs` declares only `keys` and `mapping`.
- `evdev.rs` and `bridge.rs` are compiled only into the bridge binary, through `#[path = "../kbm/…"]` (`bin/retroarch_mkb_bridge.rs:13-19`). That is why clippy prints `src/bin/../kbm/bridge.rs`. The binary uses `keys` and `mapping` from the library crate.
- The split is sound because it keeps device `unsafe` out of the library. Only the file location misleads.
- Simplify: move to `src/bin/retroarch_mkb_bridge/{main,bridge,evdev}.rs` and drop both `#[path]` lines. Update `Cargo.toml:15`, the `include_str!` at line 284 (it must still cover `main.rs`), and the paths in README and REQUIREMENTS. The binary name stays the same.

## Already good, do not touch
1. `vdf.rs`: small, depth-limited, never panics, well tested.
2. `compute_right_stick`, the presets and the late-tick scaling around them.
3. The bridge lifecycle: pad only while a game is loaded, mice only by default, sysfs check before opening a device, single-instance lock.
4. The `.cfg` fence logic that survives RetroArch dropping comments, and the reversible `.opt` handling.
5. `SteamAccountId`, the `SYSTEM_RULES` table, and the conservative fuzzy title match.

**Suggested order:** H1, H2, H3/H4, H5/H6, then D1 together with H7, then H8/H9.

