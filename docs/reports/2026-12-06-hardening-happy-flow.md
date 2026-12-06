# Happy-flow report: hardening cycle (2026-12-06)

Built debug (`target/debug/save_game_manager`, `target/debug/retroarch-mkb-bridge`) and release (`target/release/save_game_manager`, `target/release/retroarch-mkb-bridge`) binaries executed inside an isolated temporary directory (`SAVEVAULT_DATA_DIR`, `SAVEVAULT_CONFIG`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`).

| # | Scenario | Command | Result | Verdict |
|---|---|---|---|---|
| 1 | Release binary version check | `target/release/save_game_manager --version` | Printed `SaveVault 1.0.0-rc.3`; exit 0 | Pass |
| 2 | Release git round-trip verification | `target/release/save_game_manager --check-git` | Bare repo init, snapshot commit, push, fetch succeeded (`Local snapshot, upload and download: ok`); exit 0 | Pass |
| 3 | 3-level CLI help contract | `--help`, `<cmd> --help` (`--status`, `--sync-all`, `--wrap`, `--doctor`, `--explain-config`), `help`, and `help <topic>` across all 7 topics (`config`, `env`, `secrets`, `preview`, `exit-codes`, `examples`, `troubleshooting`) | All invocations printed expected help content and exited 0 | Pass |
| 4 | Environment & configuration diagnostics | `--doctor`, `--doctor --json`, `--explain-config`, `--explain-config --json` (with test PAT and credentialed HTTPS remote URL) | Reported `healthy: true`, `secrets_mode_owner_only: true`, source provenance, `custom_remote: "https://alice:***@git.example.org/org/repo.git"`, and omitted secret values everywhere; exit 0 | Pass |
| 5 | Dry-run detection preview plan | `--detect --preview-file <tmp>/out/detect-plan.json` | Initially exposed legacy-config mutation on load (**fixed** via `load_config_read_only` + `ConfigStore::load_read_only`, regression test `preview_config_store_load_does_not_mutate_legacy_config_on_disk`); post-fix wrote preview JSON (`mode: "preview"`) and left `config.json` byte-identical; exit 0 | Pass |
| 6 | Tracked game snapshot, trial, restore, and wrapper lifecycle | `--status --json`, `--sync demo --json` (v1 & v2), `--history demo --json`, `--trial-start demo <v1> --track`, `--trial-status --json`, `--trial-end demo`, `--restore demo <v1> --json`, `--wrap demo -- true`, `--wrap demo -- sh -c 'exit 42'` | Recorded v1 & v2 snapshots, temporarily loaded v1 during trial & reverted cleanly to v2 on `--trial-end`, restored v1 on `--restore`, returned exit `0` on `--wrap ... true` and forwarded `42` on `exit 42` | Pass |
| 7 | Bridge binary help & udev rules | `target/release/retroarch-mkb-bridge --help`, `--print-udev-rule` | Printed bridge modes, exit codes (`0/1/2/130`), and `/dev/uinput` udev rule cleanly; exit 0 | Pass |

## Not covered

- Interactive eframe desktop window rendering (`SaveVaultApp`) and physical `/dev/uinput` evdev translation require a live display server and kernel uinput device access and were covered through unit tests (`app::*`, `kbm::*`, `retroarch_mkb_bridge` tests) rather than interactive window/hardware sessions.
