# Happy-flow report: multi-account Steam saves (2026-11-30)

Debug build of the working tree, run against a throwaway home folder with a fake Steam install:
`appmanifest_4200.acf` ("Family Co-op"), `config/loginusers.vdf` naming account 111 "Alice",
and Steam Cloud saves under `userdata/111/4200/remote` and `userdata/222/4200/remote`.

| # | Scenario | Command | Result | Verdict |
|---|---|---|---|---|
| 1 | Two accounts with Steam Cloud saves | `--detect` | Both folders found, tagged `<Steam 222>` and `<Alice (111)>` (Steam name from `loginusers.vdf`); 85 % "Steam Cloud folder" | Pass |
| 1b | Same, tracked | `--scan`, `--status` | "Found Steam Cloud save folders for 2 Steam accounts."; `steam accounts: Bob (222) [off], Alice (111) [on]` after step 2 | Pass |
| 2 | Label account 222 by its SteamID64, back up only Alice | `--label-steam-account 76561197960265950 Bob`, `--steam-accounts family alice`, `--sync-all` | Label stored under 222; Bob off, Alice on; only `steam_111/slot.sav` reaches the repository | Pass |
| 2b | Same | `--status --json` | `steam_accounts: [("222","Bob",false), ("111",null,true)]`, `steam_account_labels: {"222":"Bob"}` | Pass |
| 3 | A third account appears | `--scan` | "new Steam account folder for Family Co-op: Steam 333 at …"; the user's earlier choices (Bob off) are kept | Pass |
