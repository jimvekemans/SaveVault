# Happy-flow report: Windows launchers and store switches (2026-11-29)

Debug build of the working tree, run against throwaway home folders (`HOME`, `XDG_*` and
`SAVEVAULT_DATA_DIR` pointed at a scratch folder). Launcher files were built from the documented
formats (see `tests/fixtures/launchers/README.txt`); no real Rockstar, Battle.net or Humble
install was available, so these readers stay **unverified against real files**.

| # | Scenario | Command | Result | Verdict |
|---|---|---|---|---|
| 1 | Battle.net in a Lutris prefix (`~/Games/battlenet`, plus Lutris's own "Battle.net" entry), Rockstar in `~/Games/rockstar`, Humble in `~/Games/humble` | `--detect` | 3 games: `battlenet:diablo_iv`, `rockstar:grand_theft_auto_v`, `humble:hades`; the Lutris "Battle.net" launcher entry and the Rockstar `Launcher` folder are left out; exit 0 | Pass |
| 1b | Same, tracked | `--scan`, `--status` | Saves resolve inside each game's own prefix (Hades: `<prefix>/drive_c/users/steamuser/Documents/Saved Games/Hades`); repository folders `battlenet/…`, `rockstar/…`, `humble/…` | Pass |
| 2 | Humble switched off with Hades tracked, save changed | `--sync-all`, `--sync-all --json` | Hades skipped: "paused: Humble App is turned off in Settings"; `needs_attention: false`; exit 0 | Pass |
| 2b | Same | `--status` | `Humble App off (…, 1 tracked game(s) paused)`; Hades `Paused (store off)` | Pass |
| 2c | Same | `--sync hades` | "Note: Humble App is turned off in Settings; backing up Hades anyway because you named it."; snapshot saved; exit 0 | Pass |
| 2d | Same | `--wrap hades -- true` | Prints the pause before and after play; no snapshot; exit 0 | Pass (after adding the progress line) |
| 2e | Humble switched back on | `--sync-all`, `--history hades` | Saved; history shows all three snapshots | Pass |
| 3 | Desktop app | `SAVEVAULT_SCREENSHOT` captures | Settings opens with **Game stores** at the top (one line per store with "N tracked / N paused" and where it is looked for; folders folded under one expander). Games list shows a "Paused (1)" chip and the paused game's reason. First-run card offers "Look in:" switches. | Pass (after moving the card to the top and compacting it) |
