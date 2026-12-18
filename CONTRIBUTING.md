# Contributing to SaveVault

Thanks for helping. This page is the short version of how the project works; the README
describes what SaveVault does, and `DECISIONS.md` records why it is built the way it is.

## Set up

```bash
rustup target add wasm32-unknown-unknown   # plugin modules are WebAssembly
cargo build
cargo run                                  # the window; `cargo run -- --help` for the CLI
```

## Before you open a pull request

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo build --release -p save-notes --target wasm32-unknown-unknown   # lets the plugin test run
cargo test --workspace --all-features
```

CI runs the same on Linux, Windows and macOS. A few house rules, so reviews stay short:

- Code reads top to bottom: builders and named structs instead of long argument lists, enums
  instead of `bool` flags, comments that say *why*.
- Tests are named as sentences (`a_path_that_leads_out_of_the_save_folder_is_refused`).
- Text the player sees is plain and calm: say what happened and what to do next.
- Sizes, spacing and colours come from `src/ui/` (`Gap`, `Inset`, `TextSize`, the palette), never
  from numbers in a view.
- A change of direction goes into `DECISIONS.md` as a row.
- Nothing is written into another program's settings, and nothing runs in the background,
  unless the player turned it on after a plain warning.

## Adding a plugin

Most new features that are not about backing up saves belong in a plugin: a tab of its own in
the sidebar, released and updated apart from the app. `docs/PLUGINS.md` is the full contract.

1. **Start it**: `scripts/new_plugin.sh <id> "<Name>" "<summary>"`. This makes `plugins/<id>/`
   with a manifest, a crate whose tab shows a heading and a button, a test, and adds it to the
   workspace.
2. **Write it** in `plugins/<id>/src/lib.rs`: `render` builds the tab from SaveVault's widgets
   every frame; `call` asks SaveVault for games, save files, the plugin's own settings or HTTPS
   to hosts it named. `plugins/save-notes` is a complete example.
3. **Ask for the least** in `plugin.json`: `"saves": "none" | "read" | "read-write"` and
   `"network": [hosts]`. Every permission is shown to the player before they install, and the
   sandbox enforces it.
4. **Try it**: `cargo test -p <id>`, then `scripts/build_plugin.sh <id>` and
   `SAVEVAULT_PLUGIN_DEV=target/plugins/<id> cargo run`. The tab appears with a *Development*
   badge.
5. **Release it** (maintainers): raise `version` in `plugin.json`, merge, and push the tag
   `plugin-<id>-v<version>`. The plugin release workflow builds it, publishes it and adds it to
   the signed plugin list. The app does not need a release.

Something the sandbox cannot do (talk to a device, run another program) needs a *helper*, a
native program that a SaveVault feature starts; see `docs/PLUGINS.md`, section 1, and expect a
longer review.

Working with an AI coding assistant? This repository has a Claude Code skill for plugins in
`.claude/skills/savevault-plugin/`; it follows the same steps.
