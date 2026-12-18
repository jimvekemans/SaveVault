---
name: savevault-plugin
description: Build, change, test or release a SaveVault plugin (a sandboxed WebAssembly tab in the sidebar and/or a native helper program), or change the plugin system itself (savevault-plugin-api, src/plugins/, the signed plugin list). Use whenever the request mentions a SaveVault plugin, a new tab or tool for SaveVault that is not part of the app, plugins/<id>/, plugin.json, sv_render/sv_call, the plugin index, plugin-index, or plugin releases — for example "write a plugin that edits Elden Ring characters", "add a Save notes feature as a plugin", "why doesn't my plugin's tab show", or "release mouse-look 1.1".
---

# SaveVault plugins

`docs/PLUGINS.md` is the contract and wins over this file; read the section you need before
changing anything there. This skill is the working procedure on top of it.

## Decide what kind of plugin it is

| The feature needs | Make it |
|---|---|
| A tab: UI, reading or changing save files, its own settings, HTTPS to named hosts | A **module** only (`"module": true`, a `tab`) |
| Devices, other processes, files outside save folders, anything the sandbox refuses | A **helper** (`helpers: [...]`), started by a SaveVault feature, plus that feature in the app |
| Both | A module for the UI; the helper only for what the sandbox cannot do |

Push back once if a helper is proposed for something a module can do: a helper runs as the player
with full access, and the card says so. A save editor (one game's save format, characters across
slots) is a module with `"saves": "read-write"`.

## Start one

```sh
scripts/new_plugin.sh <id> "<Name>" "<one-line summary>"   # plugins/<id>/, joins the workspace
rustup target add wasm32-unknown-unknown                   # once per machine
CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4 cargo test -p <id>
scripts/build_plugin.sh <id>                               # target/plugins/<id>/
SAVEVAULT_PLUGIN_DEV=target/plugins/<id> cargo run         # the tab, with a Development badge
```

`plugins/save-notes` is the worked example; copy its patterns before inventing new ones.

## Writing the module

- Implement `Plugin::render(&mut self, ui, input)`; the plugin owns all its state. Build the tab
  only from `Ui` (heading, text, muted, mono, badge, button, checkbox, slider, text_field,
  text_area, choice, card, subcard, notice, row, columns, gap, separator, spinner, canvas). Never
  hard-code spacing or colours: use `Gap`, `Tone`, `TextSize`, `Paint::Tone`, so it follows the
  app in light, dark and narrow windows.
- Every stateful widget needs a `key` that is unique on the page and stable between frames. An
  interaction arrives on the next frame, keyed by it.
- `render` runs every frame: no slow work in it. Fetch data once and keep it (see how
  `save-notes` loads games and files only when the chosen game changes). The fuel budget stops a
  module that takes about a second.
- Backend calls go through `call(&Request::...)` and return `Reply::Ok(json)` or
  `Reply::Error(text)`; always handle the error and show it (a `notice` with `Tone::Error`).
- `net.fetch` answers at once with an id; the response comes later as `Event::NetDone` in
  `Plugin::event`. Show a spinner meanwhile.
- `saves.write` makes a safety backup first and is refused while the game runs; say so in the
  tab before offering to write. Paths are `/`-separated and relative to `save_folders[folder]`.
- There is no file system, clock or thread in the sandbox. Keep settings with `storage.get` /
  `storage.set` (at most 1 MiB in total).

## The manifest (`plugins/<id>/plugin.json`)

- `id` is the folder name and the crate name. `version` is `major.minor.patch`; raise it for
  every release (the tag must match it).
- Ask for the least: `"saves": "none" | "read" | "read-write"`, `network` lists exact hosts.
  Each permission becomes a line on the plugin's card, and an update that adds one is flagged to
  the player, so never widen permissions casually.
- `api` stays `1` unless the contract changed (then also `SUPPORTED_APIS` and `docs/PLUGINS.md`).

## Testing

- Native unit tests: `guest::testing::answer_with` stands in for SaveVault, `guest::render_json`
  renders one frame. Name tests as sentences, as everywhere in this repo.
- In the real sandbox: build the module, then a test like `tests/plugin_tests.rs`.
- Look at it: `SAVEVAULT_PLUGIN_DEV=target/plugins/<id>` plus `SAVEVAULT_VIEW=plugin:0` and
  `SAVEVAULT_SCREENSHOT=<file.ppm>` captures the tab; check light, dark and `SAVEVAULT_SIZE=640x720`.
  Screenshots show the player's games and paths: keep them under `target/`.
- Before handing over: `cargo fmt --all`, `cargo clippy --workspace --all-targets --all-features
  -- -D warnings`, the same clippy with `--target wasm32-unknown-unknown -p <id>`, and
  `cargo test --workspace --all-features` (with `CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4`).

## Releasing

Commit, then tag `plugin-<id>-v<version>` and push the tag (only when the user asks).
`.github/workflows/plugins.yml` builds, publishes the files under that tag, adds the release to
the signed `plugins.json` and signs it. Never handle the signing key: it lives only in the GitHub
secret `PLUGIN_INDEX_SIGNING_KEY`. If `INDEX_PUBLIC_KEY` in `src/plugins/index.rs` is empty, the
maintainer has not made the key yet (`docs/PLUGINS.md`, section 7) and released apps offer no
plugins; say so rather than working around it.

## Changing the plugin system itself

- Types and the ABI live in `crates/savevault-plugin-api` and are shared by app and plugins: an
  incompatible change needs a new API version, kept side by side with the old one.
- Trust: only a valid signature over `plugins.json` makes files acceptable. Never add a way to
  install unsigned plugins for players, to switch the key at run time, or to skip the hash check
  of installed files.
- Every new host method must check permissions in `src/plugins/host.rs` before touching anything,
  and get a test that a plugin without the permission is refused.
- Record decisions in `DECISIONS.md`; follow the house style in `rust-building-blocks`.
