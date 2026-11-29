# Break-it report: Windows launchers and store switches (2026-11-29)

Same setup as the happy-flow report; a separate throwaway home full of bad input.

| Area | Attempt | What happened | Verdict |
|---|---|---|---|
| Files | 4 KB of random bytes as `product.db` | No games, no error | Pass |
| Files | `product.db` cut after 20 bytes | No games | Pass |
| Files | Humble `config.json`: not JSON / `"game-collection-4": "oops"` / unreadable (mode 000) | No games, no error | Pass |
| Files | Game listed in `product.db` but its folder deleted | Not listed | Pass |
| Paths | Prefix named `Spiel Ä ö 🎮` (spaces, accents, emoji) | Max Payne 3 found | Pass |
| Paths | Battle.net game on `D:` (Wine `dosdevices/d:` symlink) | Overwatch found at the symlink target | Pass |
| Duplicates | Same Rockstar game in two prefixes | Listed once (first prefix wins) | Pass |
| Duplicates | Lutris "Battle.net" entry whose prefix has no readable games | Kept (only dropped once its games are found) | Pass |
| Scale | 65 prefixes in `~/Games` (60 empty) | `--detect` 0.53 s (debug build, database cached) | Pass |
| Pause | Linked copy on another store (Steam copy paused, GOG copy newer, `sync_across_providers`) | **Failed first**: the cross-store step overwrote the paused Steam copy's saves. Fixed: paused stores neither give nor receive saves in passes that respect the pause. Now a test (`linked_copy_on_another_store_does_not_overwrite_a_paused_store`). | Fixed |
| Pause | Restore / profile switch on a paused game | Still recorded as a snapshot (those actions ignore the pause); test `rollback_of_a_paused_game_still_records_its_snapshot` | Pass |
| Pause | Newer cloud saves for a paused game | Not restored while off; restored on the next pass after switching on (test) | Pass |
| Pause | Store switched during a running background job | The job's result only replaces game bookkeeping, never the store switches (`merge_job_config`), so the switch survives; it applies from the next pass | Pass (by code review) |
| Compatibility | Config with a store name this version doesn't know | Reads as "Other", config not moved aside (test with `FutureStore`) | Pass |
| Compatibility | Repository catalog with an unknown store name | Adopted (test); an unreadable catalog is now reported on stderr instead of ignored silently | Pass |
| Compatibility | The older installed build (`~/.local/bin`, 22 Nov) on a new config | Fails: `unknown variant 'Ea'` — that build predates the EA app support too. The fallback only protects versions from this one on; the desktop app of an older build would move such a config aside. | Known limit: update every PC |
| CLI | `--status --json` shape | Same keys; paused games report state `Paused (store off)` | Pass |
| CLI | Exit codes with a paused store | `--sync-all`, `--sync <name>`, `--wrap` all exit 0 (a pause is not "needs attention") | Pass |

## Not covered
- Real launcher files (Rockstar, Battle.net `product.db`, Humble `config.json`): no install was
  available. The readers follow the documented formats and tolerate surprises (empty result), but
  a real file may use other field names (Humble) or layout (Battle.net).
- Native Windows and macOS runs.
