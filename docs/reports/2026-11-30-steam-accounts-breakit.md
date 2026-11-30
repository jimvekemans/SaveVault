# Break-it report: multi-account Steam saves (2026-11-30)

Same setup as the happy-flow report.

| Area | Attempt | What happened | Verdict |
|---|---|---|---|
| CLI | `--steam-accounts family nobody` | "No Steam account on Family Co-op matches 'nobody'. Available: Bob (222), Alice (111), Steam 333"; exit 1 | Pass (the list first showed "Steam 111" without the Steam name; fixed) |
| CLI | Same label on two accounts, then `--steam-accounts family bob` | "'bob' matches several Steam accounts … Use the numeric account ID."; exit 1 | Pass |
| CLI | `--label-steam-account` with `0`, `abc`, `76561197960265728` (the base, no account), `007` | Each: "'…' is not a valid Steam3 Account ID or 17-digit SteamID64."; exit 1 | Pass |
| CLI | Unknown game; missing arguments | "No tracked game matches …" / "Missing … See --help."; exit 1 | Pass |
| Choice | Every account switched off, then `--sync-all` | **Said "no saves yet" at first** (misleading). Now "skipped Family Co-op (every save folder is switched off)", exit 0, nothing written. Test `game_with_every_folder_switched_off_says_so`. | Fixed |
| Choice | `--steam-accounts family all` | Every account back on | Pass |
| Files | `loginusers.vdf` nested 50,000 deep; 3 KB of random bytes | `--status` / `--detect` exit 0; nesting past 32 levels is skipped (`vdf::very_deep_nesting_is_cut_off`) | Pass |
| Detection | Save folders named like dates (`20241101`, `20241102`) or slots (`10001`, `10002`) | Not split into "accounts" any more: only SteamID64 folders and accounts known on this PC count (test `numbered_save_folders_are_not_split_into_accounts`) | Pass (was a false positive before) |
| Detection | Paused / large new account folder on rescan | Reported in the scan summary and the app's Activity log; folders over 256 MB start off and say so | Pass (was silent before) |

## Not covered
- A real multi-account Steam install (family sharing) and games that keep SteamID64 folders inside a
  Proton prefix were only exercised through the automated tests, not on a real install.
