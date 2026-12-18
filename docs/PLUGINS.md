# SaveVault plugins

This is the contract between SaveVault and its plugins: how the app finds and trusts a plugin,
how a plugin draws its own tab, what it may ask SaveVault to do, and how plugins are released
and updated apart from the app. `crates/savevault-plugin-api` holds every type named here; the
app and the plugins both build against it, so they cannot disagree about the format.

## 1. What a plugin is

A plugin is a package with an id (`save-notes`), a version (`0.2.0`) and up to two parts:

| Part | What it is | Runs where | Can do |
|---|---|---|---|
| **Module** (`plugin.wasm`) | WebAssembly, usually Rust built with `savevault-plugin-api` | Inside SaveVault, in a sandbox (wasmi) with a fuel and memory limit | Draw its tab with SaveVault's widgets, and call the [host methods](#4-backend-host-methods) its [permissions](#5-permissions) allow. Nothing else: no files, no network, no processes of its own |
| **Helper** (a program per system, such as `linux-x86_64`) | A native executable | Outside the sandbox, as you | Anything you can. Only SaveVault's own features start helpers, never a module. Shown to the player as *Runs its own program on your PC* |

The mouse-look plugin is a helper only (`retroarch-mkb-bridge`); its settings live in
SaveVault's Controls tab. A save editor for one game series would be a module only.

## 2. How SaveVault accepts a plugin

```
plugins.json  ──signed with──►  plugins.json.minisig        (release "plugins", rolling)
     │ lists every version of every plugin: manifest, files, size, SHA-256
     ▼
SaveVault checks the signature with the public key built into it   (src/plugins/index.rs)
     │ refuses an index older than the newest one it has seen (sequence number)
     ▼
downloads the version's files from their URLs, keeps them only if size and SHA-256 match
     │ <data folder>/plugins/<id>/<version>/  +  the signed index it came from
     ▼
before every load or start: signature and hashes are checked again
```

- **One trust anchor**: the minisign public key in `src/plugins/index.rs`
  (`INDEX_PUBLIC_KEY`; a test build or a fork may build in its own with
  `SAVEVAULT_PLUGIN_INDEX_KEY`). The private key lives only in the GitHub secret
  `PLUGIN_INDEX_SIGNING_KEY`. Nothing is trusted because of where it was downloaded from, so
  `SAVEVAULT_PLUGIN_INDEX` may point the app at another copy of the list (`https://` or
  `file://`) and it is checked the same way.
- **Only the project's index.** There is no "install from file" for players. For plugin authors,
  `SAVEVAULT_PLUGIN_DEV=<folder>` loads one unsigned plugin from a folder with `plugin.json` and
  `plugin.wasm`, shown with a *Development* badge.
- **A helper next to SaveVault's own program** (a distro package, or `target/` in a developer
  build) is used as it is: it came with the app.
- **API versions.** The app runs modules of the API versions it lists
  (`savevault_plugin_api::SUPPORTED_APIS` in the app's copy). From the index it offers the
  newest version of each plugin whose `api` it supports, so an older app keeps getting the last
  plugin version that works for it.

## 3. Frontend: the plugin's tab

A module with a `tab` in its manifest gets its own entry in the sidebar, under SaveVault's own
pages, with its label and one of SaveVault's icons. While the tab is open SaveVault calls the
module once per frame:

```
SaveVault ── RenderInput { width, interactions, theme } ──►  sv_render
          ◄────────────── Node tree (JSON) ─────────────────
draws the tree with its own widgets and spacing, notes clicks and edits as interactions
```

The tree is made of SaveVault's building blocks, so a plugin looks like the rest of the app in
light and dark and at every window width:

| Node | Drawn as |
|---|---|
| `Heading`, `Text { tone, size }`, `Mono`, `Badge` | SaveVault's text sizes (`TextSize`) and tones (normal, muted, ok, warn, error) |
| `Button { key, tone }` | `ActionButton` (primary, secondary, ghost, danger) |
| `Checkbox`, `Slider`, `TextField { width }`, `Choice` | SaveVault's checkbox, slider, `text_field` with `FieldWidth`, `SegmentedPill` row |
| `Card`, `Subcard`, `Notice { tone }`, `Row`, `Columns` | `panel_frame`, `subcard_frame`, `notice_frame`, a wrapping row, side-by-side columns that stack on narrow windows |
| `Gap` | the spacing scale (`Gap::Tight` to `Gap::Section`) |
| `Canvas { height, shapes }` | free drawing: rectangles, circles, lines and text in palette colours or plain RGBA, for whatever the widgets above do not cover |
| `Spinner`, `Separator` | the same as everywhere else |

Interactions come back on the next frame, keyed by the widget's `key`: `Clicked`, `Toggled`,
`Value`, `Text`, `Chose`, and the pointer position over a canvas. A plugin keeps its own state;
SaveVault keeps none for it beyond the text being typed.

## 4. Backend: host methods

A module calls `sv_call` with a JSON `Request` and gets a JSON `Reply` (`Ok(value)` or
`Error(text)`). Every call is checked against the plugin's permissions first.

| Method | Permission | Does |
|---|---|---|
| `games.list` | none | Tracked games: id, name, store, save folders |
| `games.selected` | none | The game open in the Games page, if any |
| `saves.list { game }` | `saves: read` | Files in the game's save folders (relative paths, sizes, times) |
| `saves.read { game, folder, path }` | `saves: read` | One file, base64, up to 64 MiB |
| `saves.write { game, folder, path, data }` | `saves: read-write` | Refused while the game runs. SaveVault makes a safety backup of the game's saves first, then replaces the file atomically. The path must stay inside the save folders |
| `storage.get { key }`, `storage.set { key, value }` | none | The plugin's own JSON settings, in its data folder |
| `net.fetch { url, http_method, body }` | `network: [hosts]` | HTTPS to a listed host only. Answers at once with a request id; the response arrives later as the event `NetDone` |
| `log { text }` | none | A line in Activity, marked with the plugin's name |

Events SaveVault sends with `sv_event`: `GameSelected`, `SessionStarted`, `SessionEnded`,
`NetDone`.

### The WebAssembly ABI (API version 1)

| Export | Signature | Meaning |
|---|---|---|
| `sv_api` | `() -> i32` | The API version the module was built for |
| `sv_alloc` | `(len: i32) -> i32` | Memory for SaveVault to write input into |
| `sv_free` | `(ptr: i32, len: i32)` | Frees what `sv_alloc` or a reply returned |
| `sv_render` | `(ptr: i32, len: i32) -> i64` | Input: `RenderInput` JSON. Output: `(ptr << 32) \| len` of a `Node` JSON |
| `sv_event` | `(ptr: i32, len: i32)` | Input: `Event` JSON |

| Import (`savevault`) | Signature | Meaning |
|---|---|---|
| `sv_call` | `(ptr: i32, len: i32) -> i64` | `Request` JSON in, `Reply` JSON out, packed like `sv_render` |

Limits: 64 MiB of memory, a fuel budget per call (about a second of work), 1 MiB of tree per
frame. A module that runs out, traps or answers nonsense is stopped and its tab says why; the
rest of SaveVault carries on. `savevault-plugin-api` (feature `guest`) implements all of this,
so a Rust plugin only writes `fn render(&mut self, ui: &mut Ui, input: &RenderInput)`.

## 5. Permissions

Declared in the manifest, signed with the index, shown on the plugin's card before **Install**
as short lines, and enforced for modules:

| Manifest | Shown as |
|---|---|
| `saves: read` | Reads the save files of your games |
| `saves: read-write` | Changes save files of your games (SaveVault keeps a copy first) |
| `network: ["api.example.com"]` | Uses the internet: api.example.com |
| `helper: { reason }` | Runs its own program on your PC: *reason* |

An update that asks for more than the installed version says so next to its **Update** button.

## 6. Updates, apart from the app

- SaveVault fetches the index when Settings › Plugins opens and, if a plugin is installed, at
  most once a day. Nothing is installed or updated without a click.
- A plugin release does not need an app release, and an app release does not touch plugins.
- Each plugin is updated on its own (**Update** on its card, or `--update-plugin <id>`), and
  uninstalled on its own (**Uninstall** on its card, after a confirmation, or
  `--remove-plugin <id>`): its files and what it kept are deleted, saves are not touched.

Wherever a plugin shows up, a plug icon says so: on its sidebar entry, in the line above its
tab (with a **Plugin settings** link), and on its card in Settings › Plugins.

## 7. Releasing a plugin

1. Its source is `plugins/<id>/` with a `plugin.json` manifest (no files, sizes or hashes: the
   release adds those).
2. Push a tag `plugin-<id>-v<version>` matching the manifest's version.
3. `.github/workflows/plugins.yml` builds the module (`wasm32-unknown-unknown`) and helpers,
   uploads them to a release with that tag, adds the version to `plugins.json` with
   `plugin-index add` (which raises the sequence number), signs it with minisign and uploads both
   files to the rolling `plugins` release.

### One-time signing setup (maintainer)

```sh
cargo run -p plugin-index -- keygen plugin-index.pub plugin-index.key   # asks for a password
```

(`minisign -G -p plugin-index.pub -s plugin-index.key` makes the same files.)

- Put the line it prints (it starts with `RW`) into `INDEX_PUBLIC_KEY` and release the app.
- Add GitHub secrets `PLUGIN_INDEX_SIGNING_KEY` (contents of `plugin-index.key`) and
  `PLUGIN_INDEX_SIGNING_PASSWORD`. Keep `plugin-index.key` offline as well; losing it means a new
  key and an app release.

## 8. Writing one

`scripts/new_plugin.sh <id> "<Name>" "<summary>"` makes all of the below, joins it to the
workspace and adds a test; `CONTRIBUTING.md` has the short version of these steps. By hand:

```toml
# plugins/<id>/Cargo.toml
[lib]
crate-type = ["cdylib"]

[dependencies]
savevault-plugin-api = { path = "../../crates/savevault-plugin-api", features = ["guest"] }
```

```rust
use savevault_plugin_api::guest::{Plugin, Ui, export_plugin};
use savevault_plugin_api::{ButtonTone, RenderInput};

#[derive(Default)]
struct Hello { clicks: u32 }

impl Plugin for Hello {
    fn render(&mut self, ui: &mut Ui, _input: &RenderInput) {
        ui.heading("Hello");
        if ui.button("count", "Click me", ButtonTone::Primary) {
            self.clicks += 1;
        }
        ui.text(format!("Clicked {} times", self.clicks));
    }
}

export_plugin!(Hello);
```

Add the folder to `members` in the top `Cargo.toml` (the crate's name is the plugin id), then:

```sh
rustup target add wasm32-unknown-unknown        # once
scripts/build_plugin.sh <id>                     # writes target/plugins/<id>/
SAVEVAULT_PLUGIN_DEV=target/plugins/<id> cargo run
```

A plugin's own tests run natively: `savevault_plugin_api::guest::testing::answer_with` stands
in for SaveVault, and `guest::render_json` renders one frame. `plugins/save-notes` is a complete
example, and `tests/plugin_tests.rs` runs it in SaveVault's sandbox.

## 9. Where the code is

| Part | File |
|---|---|
| The contract (types, ABI helpers, guest side) | `crates/savevault-plugin-api/` |
| Signed index, key | `src/plugins/index.rs` |
| Install, update, remove, checks | `src/plugins/mod.rs` |
| The sandbox | `src/plugins/runtime.rs` |
| Host methods and permissions | `src/plugins/host.rs` |
| Sidebar tabs, jobs, offers | `src/app/plugins_ui.rs`, `src/app/sidebar.rs` |
| Drawing a tree | `src/app/plugin_view.rs` |
| Settings › Plugins | `src/app/views/settings/plugins.rs` |
| Command line | `src/cli/plugins.rs` |
| Index tool, release | `crates/plugin-index/`, `scripts/build_plugin.sh`, `.github/workflows/plugins.yml` |
