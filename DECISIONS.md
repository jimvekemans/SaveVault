# Project Decisions

| Date | Topic | Decision | Rationale |
|---|---|---|---|
| 2026-12-06 | Working tree baseline | Fold fixes for the 8 modified storage-stats files directly into Wave 1 | Avoids throwaway WIP commits and fixes new bare `bool` / `cat-file` pipe issues in one coherent hardening cycle |
| 2026-12-06 | Runtime model | Keep blocking synchronous I/O (`std::thread`, `ureq`, `std::process::Command`); zero `tokio` | Application has no high-concurrency server workload; sync-by-default keeps control flow simple and binaries lean |
| 2026-12-06 | Crate layout | Keep single crate (`save_game_manager` library + `save_game_manager` & `retroarch-mkb-bridge` binaries) | Domain modules are cohesive and only one repository consumes them |
| 2026-12-06 | Analytical / warehouse DB | N/A | Storage uses JSON config/secrets, gzipped PCGamingWiki index, and a local/remote Git mirror |
| 2026-12-06 | Work-item identity | `(GameId, profile_id, live_fingerprint / mirror_digest)` | Uniquely identifies each tracked game profile and detects local vs mirror state changes |
| 2026-12-06 | Package / binary naming | Keep `save_game_manager` binary name; rename internal GUI struct to `SaveVaultApp` | Preserves existing Steam `--wrap` launch options, `.desktop` autostart files, and release packaging while eliminating internal `*Manager` drift |
| 2026-12-06 | CLI parser | Keep lightweight hand-rolled parser in `src/cli/` and `retroarch-mkb-bridge` (instead of `clap`) | Preserves 100% compatibility with existing `--flag` / `--wrap <GAME> -- %command%` CLI invocation while supporting 3-level `--help`, `ExitCode` `0/1/2/3/130`, and full contract tests |
| 2026-12-06 | Error boundary (`thiserror` + `miette`) | Typed `thiserror` errors at CLI, config, safety, and file boundaries + `miette` rendering at entrypoints; keep internal `anyhow` in `sync_engine` / `git_ops` for now | Delivers typed failure classification and rich diagnostics at boundaries immediately; full internal `sync_engine` / `git_ops` conversion is staged as follow-up work |
| 2026-12-06 | Observability (`tracing`) | Use `tracing` + `tracing-subscriber` behind `crate::log` (TTY/`NO_COLOR` console + rotating `0600` JSONL + GUI ring buffer) | Libraries emit scrubbed events via `crate::log` / `tracing`; only binary entrypoints subscribe |
| 2026-12-06 | Windows SSH keygen passphrase | Keep `ssh-keygen -N` fallback on Windows while using `SSH_ASKPASS` on Unix | OpenSSH on Windows lacks reliable POSIX shell `SSH_ASKPASS` scripts without platform helper wrappers; Unix avoids cmdline exposure |
