# SaveVault (`save_game_manager`)

SaveVault finds your installed games and where they keep their saves, keeps a history of
every change, lets you go back to any earlier point, keeps separate **profiles** (characters,
playthroughs, modded runs) for games that have no such feature, remembers the **mod setup**
each snapshot was made with, and syncs everything between PCs through a private git
repository (GitHub or any remote you own).

It is a Rust application (`save_game_manager` desktop UI + full CLI, with `default-run` configured).
Optional features that need a program of their own get it as a [plugin](#plugins), downloaded
only when the player turns the feature on; the first is `retroarch-mkb-bridge` for RetroArch
mouse look on Linux.
See [REQUIREMENTS.md](./REQUIREMENTS.md) for the requirement history and test traceability.

---

## What it does

### Finds saves by itself

Detection combines four sources and reports a confidence and a plain-language reason for
every game:

| Source | How | Confidence |
|---|---|---|
| **Save location database** | The community [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest) (PCGamingWiki data, MIT) with ~22,600 games that list save paths. Downloaded once (≈18 MB), stored as a 1.7 MB index, refreshed weekly with a conditional request. Matched by Steam / GOG / Lutris id, then title, then install folder name. | 97 % (70 % when the location is known but no saves exist yet) |
| **Steam Cloud folder** | `userdata/<user>/<appid>/remote` | 85 % |
| **Smart scan** | Ranks folders in the game's Proton / Wine prefix and install folder by name similarity, save-like files and recency; ignores launcher, cache and crash folders. | up to 75 % |
| **Learn while playing** | When a game with no known location closes, SaveVault looks at which files changed during the session and adopts that folder. | 85 % |

Windows paths are resolved inside Proton / Wine prefixes case-insensitively, so the same
entry works on Linux, macOS and Windows. Locations are stored as portable templates
(`<winAppData>/EldenRing`, `<root>/userdata/<storeUserId>/555/remote`, …) so another machine
or a reinstall resolves the right folder on its own.

Launchers scanned: **Steam** (all library folders, Proton prefixes, non-Steam shortcuts),
**Heroic** (GOG, Epic, Amazon, sideloaded apps, with their Wine prefixes), **Legendary**,
**GOG**, **Epic Games Launcher** (classic and the new one), **Lutris**, **Bottles**,
**RetroArch** (playlists and loose ROMs with per-ROM save/state filtering), **Faugus Launcher**
(grouped under "Other" in Settings alongside sideloaded and manually added games), and on Windows
the **EA app**, **Ubisoft Connect** and the **Microsoft Store / Xbox app**. The
**Rockstar Games Launcher**, **Battle.net** and the **Humble app** are found on Windows and, on
Linux and macOS, inside the Wine prefixes Lutris, Bottles, Heroic and Faugus use (and `~/.wine`,
`~/Games/*`). Anything else can be added by hand.

Each store can be switched off in Settings > Game stores (also offered on first start). A store
that is off is not searched, and games already tracked from it are paused: kept, but left out of
automatic and "Back up everything" runs (and of `--sync-all`, `--sync-startup` and `--wrap`) until
it is switched back on. Backing up one game by hand, or with `--sync <GAME>`, still works.

Only confident results are protected automatically; guesses are listed as "Check location"
with one click to confirm or pick another folder. Games you removed are remembered and not
offered again.

A title that is spelled slightly differently from the database (a typo, a dropped letter) is
still matched; when two games are about equally close, or the title is very short, SaveVault
does not guess. A game can also ship its own `.ludusavi.yaml` in its install folder (the same
format Ludusavi uses); that file then says where its saves are and wins over the database. Only
folders inside the game (its install folder, or its Wine prefix) are used from it. A path that
starts at the root of the disk, holds `..`, or names a whole shared folder such as `<home>` is
ignored, in the save database too. A folder outside the game is shown as a suggestion that
needs your confirmation; it is never protected on the file's say-so.

A rescan never switches protection on again for a game you switched off. It only switches on a
game that had no save folder yet (for example one that came from your cloud repository).

Games are told apart by an id built from the title. A title with letters outside ASCII (Cyrillic,
Japanese, an accent) gets a short hash of those letters, so two such titles never share an id;
games you already track keep the id and repository folder they have. Two installed games with
the same title are both listed (the second one under an id that ends in its store id).

**Registry saves.** Some Windows games keep progress in the registry instead of files. For
those, SaveVault exports just the game's keys into a small folder of its own and tracks that
like any save folder; after a restore the keys are written back. In a Wine / Proton prefix
only the game's sections of `user.reg` / `system.reg` are touched, and a snapshot with no export for one of those files (one made on Windows has none) leaves it alone.

**Files SaveVault cannot read.** A file or folder it may not read (a permission problem, a share
that dropped off the network) is never backed up as a deletion: its last saved copy stays in the
snapshot, everything readable is still backed up, a warning names the place, and the game shows
**Incomplete** instead of Protected (`--status` lists the places). A restore or a safety zip that
would have to skip such a place stops instead. Git settings in a save folder (`.gitignore`,
`.gitattributes`) or in your global git configuration never change what is stored: the
repository is told to keep every file, byte for byte.

**Symbolic links** inside a save folder are followed, and a restore writes through them.
A link whose target is gone is reported. When two games track the same whole folder, SaveVault
warns, because restoring one would roll back the other.

**Multi-account Steam saves.** For family-shared or multi-user Steam games with saves in separate
`userdata/<id>/` or SteamID64 subfolders, SaveVault detects each account separately so you can
uncheck accounts you do not want to sync (partial sync), and lets you assign global labels to
Steam account IDs in Settings > Steam accounts.

### Snapshots, timeline, restore

- Every backup is a snapshot in a local git repository; only changes are stored.
- Snapshots happen when you click, when SaveVault starts, on a schedule, and **when a game
  closes** (a background watcher recognises game processes, including Steam / Proton / Wine; if it
  stops, the status bar says **AUTO-BACKUP PAUSED** and it is started again). Games that are
  running are left alone until they exit.
- The **Timeline** shows every snapshot with time, PC, label and what changed. Restoring shows a
  preview first (files replaced / brought back / removed, and mod differences).
- **Nothing overwrites live saves without a backup.** Restores, profile switches, imports,
  "Restore All" (which asks first), copies between stores and incoming cloud saves first zip the
  current files into `safety_backups/` (named in UTC), and "Put back" undoes them. The zip holds
  every file that is about to be replaced, even one your exclude rules leave out of backups. If
  the zip cannot be made, nothing changes. A game that is running, in a trial, or whose drive is
  not there is left alone. A file is deleted only when the zip or the repository holds it: names
  no zip can hold and files like `.gitkeep` stay and are listed in a warning (with safety backups
  switched off, only files the repository holds are deleted). Files are written next to their
  target and renamed, so a half-written save never exists. If SaveVault stops halfway, the next
  job puts the files back from the zip, unless you changed them since (then they stay and the zip
  is kept). It waits, and says so once, while the game is open or the drive is unplugged; until
  then the game is not backed up and nothing else is put on it. A file that existed and has no
  copy is never deleted by this: it is named instead. With no zip the game shows **Restore
  interrupted** and waits until you restore a snapshot. A profile switch that finished but was
  never recorded in the settings is undone the same way, so the files and the active profile
  always agree.
  (Edits in the Save editor are written the same way when the file is in a tracked game's save
  folder: not while the game runs, with a safety zip first. Any file is written only if it is
  still what the editor opened, atomically, and can optionally keep an in-place `<file>.sgm.bak`
  copy, which is excluded from git sync. The editor asks before it throws away unsaved edits.)
- **Use a save temporarily**: pick **Use temporarily…** on any snapshot in the **Timeline** to
  try it for a while and return to the saves that were live before — either **when the game
  closes**, **when SaveVault closes**, or **only when you press Revert**. Unsaved live progress is
  snapshotted first and archived under `trials/` (never pruned until the trial is over and saved). Only the save folders that existed when the trial began are put back. If SaveVault stops before the trial is on record, it comes back at the next start. While a trial is active, backups
  and sync for that game pause until you **Revert now** or **Keep this state**. Optionally tick
  **Track the game's changes** to store local-only checkpoints and file-level diffs (`+`/`~`/`-`)
  on this PC that you can inspect, put back, or save as a new profile afterwards.

### Profiles: several characters in a one-slot game

A profile is an independent set of saves with its own timeline. Create one as a fresh start,
a copy of the current saves, or branched from any old snapshot ("New profile from this").
Switching saves the outgoing profile, zips a safety copy, and swaps the files in the game's
save folder. Profiles sync between PCs; each PC chooses which profile is active.

### Heavily modded setups

- **Several folders per game**: extra save locations, settings, mod configuration. Each can be
  included, excluded, or marked "same for every profile" (e.g. graphics settings).
- **Include / exclude patterns** per game and globally (`autosave*`, `**/*.log`, …).
- **Mod fingerprint**: SaveVault reads the installed mod list (mod folders such as `Mods`,
  `BepInEx/plugins`, `~mods`, REFramework, Cyberpunk mod folders, and load-order files such as
  `Plugins.txt` or a Mod Organizer `modlist.txt`) and stores the names with every snapshot.
  Before restoring a snapshot made with a different setup it tells you which mods are missing or
  were added. Mod files themselves are never copied.
- Oversized saves are split into verified chunks so they fit GitHub's file limit.

### Two-way sync

Sync compares the live files, the repository copy, and what both looked like after the last
sync, per game and profile:

| Live changed | Repository changed | Result |
|---|---|---|
| no | no | nothing |
| yes | no | snapshot + upload |
| no | yes | restore the newer saves here (after a safety zip) |
| yes | yes | **conflict**: nothing is overwritten; you choose which to keep, the other is kept too |

Also handled: a reinstalled game or wiped prefix gets its saves back; an unplugged drive is
left alone; a game removed from the cloud on one PC is paused (not deleted) on the others; two
PCs that both made snapshots offline are combined game by game. A new PC learns the game list
from the cloud catalog and restores each game's saves when that game is installed.

The cloud is optional. Without it everything works locally. With it, use GitHub (SSH key or
token) or any git remote / folder (NAS, USB drive) as a custom remote.

### Backups in your cloud storage

Separate from sync, and usable without it: SaveVault can put a complete copy of your snapshot
history (every game, profile, label and version pin) as one file in your own storage account.
Google Drive is supported; others fit behind the same interface (`src/cloud_storage/`).

- **Connect** in *Settings > Cloud*, or with `--storage-connect google-drive`. You sign in on
  Google's page in your browser. SaveVault can only see the files it made itself, in a folder
  called "SaveVault Backups", and nothing else in your Drive.
- **Back up** when you click, every day or every week (while the app runs), or with
  `--storage-backup` from a timer. Nothing is sent when nothing changed. Uploads go in parts, are
  resumed after a hiccup, and are checked against the file's SHA-256. Snapshots carry on meanwhile.
- **Keep** the newest 10 of each PC (adjustable). Older ones of that PC go to the trash of your
  Drive, never straight to deletion; other PCs' backups are left alone.
- **Restore** from the list in *Settings > Cloud*, or `--storage-download latest saves.bundle` and
  `--reinstate saves.bundle`. The backup's history is added to the one on this PC and the newest saves
  of both are put in place, after a safety zip. The file is a git bundle: `git clone saves.bundle` opens it
  without SaveVault.

### Also included

Cross-store save sharing (same game on Steam and GOG/Epic), import of shared repositories and
downloaded saves (`.zip`, `.tar`, `.tar.gz`), export of a game's saves as a zip, an atomic save file
viewer/editor (JSON, config formats, hex + strings for binaries, with optional `.sgm.bak` backup),
activity log, light / dark theme (follows the desktop unless you pick one), start-at-login.

### Game versions (for early-access and alpha games)

Version tracking is off by default and can be switched on per game under *More / Advanced > Game versions* or via `--game-version`:

- **Automatic or manual**: SaveVault reads the installed build from Steam (`appmanifest_<id>.acf`, including beta branches), Legendary / Heroic Epic (`installed.json`), Heroic GOG (`version` + `buildId`), and Amazon / Nile (`installed.json`). For other launchers — or to label builds yourself — set a manual version (a manual value overrides launcher detection).
- **Protected checkpoints on update**: Every snapshot records the version it was made on. When an update is noticed, SaveVault keeps the last save of the previous version as a protected **Last save on X** checkpoint in every profile so history compaction never folds it away.
- **Safe attribution**: Updating a game does not modify its saves. Live saves stay tagged with the previous version until SaveVault sees the game run on the new version (or a save file is modified after the update timestamp). If a game starts on a new build with un-backed-up progress on disk, SaveVault snapshots it immediately as "Before update" before the new release touches the files.
- **Mismatch warnings & fast rollback**: Restoring or trying a snapshot from another version, or receiving cloud saves made on a different installed build, warns in the UI/CLI while still keeping a safety zip first. Filter by version or restore any checkpoint in the Timeline, or run `--restore <GAME> --last-on <VERSION>`.

### RetroArch: mouse look and keyboard controls

For RetroArch games SaveVault can write a per-game control override and turn mouse motion into
the right analog stick, so console shooters play with mouse and keyboard.

**This is off until you turn it on** in Settings > RetroArch ("Add mouse & keyboard controls to
RetroArch games"). While it is off SaveVault never writes to RetroArch's settings and never starts
the helper; finding RetroArch saves and launching games work either way. Turning it off again takes
SaveVault's lines back out of every game's override file and removes the helper's profile file;
each game's bindings are kept for when you turn it back on. A setup from before this switch that
already used the controls has it turned on when it upgrades.

- **Keys, mouse buttons and hotkeys are ordinary RetroArch bindings.** SaveVault writes them into
  a fenced block of the game's override file; RetroArch reads the keyboard itself, only while its
  window has focus.
- **Mouse motion goes through a small helper, `retroarch-mkb-bridge`**, the Mouse look
  [plugin](#plugins): turning the controls on downloads it (about 1 MB, Linux only), turning
  them off removes it again. It creates a virtual pad
  ("SaveVault Mouse Look") and drives its right stick. SaveVault starts it when a game with mouse
  look starts and it exits with RetroArch or when you close SaveVault, whichever comes first;
  nothing keeps running in the background. The virtual pad exists only while such a game is
  loaded, so it never shows up as a phantom controller in other games. While the mouse is still
  the bridge sleeps.
- **It reads mice only.** Keyboards are never opened unless you switch on *Read the keyboard for
  key combos* for a game, which exists for multi-key RetroArch hotkeys such as `LAlt+F`.

One-time setup (Linux): the bridge needs permission to create the virtual pad and to read mouse
motion. The Controls tab shows the exact command when it is missing; it is equivalent to

```sh
save_game_manager --print-udev-rule | sudo tee /etc/udev/rules.d/69-savevault-uinput.rules >/dev/null
sudo udevadm control --reload-rules
sudo udevadm trigger --subsystem-match=misc --subsystem-match=input
```

The rule grants `/dev/uinput` and mouse devices to the logged-in user and deliberately excludes
anything that can type. The optional key-combo mode needs one more line in that file (shipped
commented out) which lets every program in your session read keystrokes; leave it off unless
you accept that.

### Plugins

Plugins add a tab to the sidebar or a helper program, and are released and updated apart from
the app. [docs/PLUGINS.md](docs/PLUGINS.md) is the full contract; in short:

- **A module** is WebAssembly running in a sandbox inside SaveVault. It draws its own tab from
  SaveVault's widgets and spacing, and can only use what its permissions allow: read or change
  the save files of your games (SaveVault makes a safety copy before each change, and never
  changes a running game's saves), and HTTPS to the hosts it names.
- **A helper** is a program of its own, started only by SaveVault's features (the mouse-look
  bridge is one). It is shown as *Runs its own program on your PC* before you install it.
- **Trust** comes from one signed list, `plugins.json`. SaveVault checks its signature with the
  key built into it, refuses an older list than one it has seen, keeps a download only if its
  SHA-256 matches, and checks installed files again before each start.
- **Updates** are looked for when Settings › Plugins opens and once a day while a plugin is
  installed; each plugin is updated on its own click (or `--update-plugin`).

Settings › Plugins and `--plugins`, `--install-plugin`, `--update-plugin`, `--remove-plugin`
(`help plugins`) manage them. To write one, start with `scripts/new_plugin.sh` and the
[contributing guide](CONTRIBUTING.md#adding-a-plugin).

## Command line

```text
save_game_manager                       open the desktop app
  -h, --help                            show CLI help
  -V, --version                         show version
  --minimized                           open minimized (used by start-at-login)
  --status                              settings and every game with its state
  --scan | --detect                     find games and save locations (--detect only prints)
  --protect <GAME_OR_PROVIDER>          track matching scanned game(s)
  --label-steam-account <ID> <LABEL>    set (or clear) a global label for a Steam account ID
  --steam-accounts <GAME> <LIST|all>    sync only the chosen Steam account(s) for a game
  --update-db | --import-db <file>      refresh / build the save location database
  --launch <GAME>                       start a RetroArch game with its control profile
  --print-udev-rule                     print the udev rule mouse look needs
  --sync-all | --sync-startup           snapshot (and sync) games, then exit
  --sync <GAME>                         snapshot one game (id or part of its name)
  --pull                                list games saved on other PCs
  --history <GAME>                      list snapshots
  --versions <GAME> [--profile <P>]     show installed version, tracking mode, and checkpoints
  --game-version <GAME> <auto|off|VER>  configure version tracking for one game
  --restore <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--force]
                                        restore a snapshot or last save of VERSION (safety zip kept; --force allows while running)
  --profiles <GAME>                     list profiles
  --new-profile <GAME> <NAME>           create an empty profile
  --switch-profile <GAME> <PROFILE>     swap the live saves to another profile
  --reinstate [REPO_OR_PATH]            rebuild games and saves from a repository or backup file (running games are skipped)
  --wrap <GAME> -- <command...>         newest saves here, run the game, snapshot when it closes
  --storage-connect <PROVIDER>          sign in to your own cloud storage for backups (google-drive)
  --storage-disconnect                  forget it on this PC (its backups stay)
  --storage-backup [--force]            put the whole snapshot history there as one file
  --storage-list                        list the backups in it, from every PC
  --storage-download <BACKUP> <FILE>    fetch one (a name, or latest) to restore with --reinstate
  --import-ludusavi <FOLDER> [...]      list / import backups made by Ludusavi
  --compact-history <DAYS>              fold snapshots older than DAYS into one (labelled ones stay)
  --trial-start <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--revert manual|game|app] [--track]
                                        use a snapshot temporarily (with auto-revert + change log)
  --trial-status [GAME]                 show active trials and tracked changes
  --trial-end <GAME> [--keep] [--force] revert (default) or keep the trial's saves
  --allow-public-repo                   with --sync*, --wrap: upload to a PUBLIC GitHub repository anyway
  --json                                JSON on stdout for --status, --sync*, --history, --versions,
                                        --game-version, --restore, --wrap, --compact-history,
                                        --import-ludusavi, --storage-backup, --storage-list, --trial-start, --trial-status, --trial-end,
                                        --doctor, --explain-config, --delete-snapshot, --delete-backup
  --config <FILE>                       use another config.json (the file must exist)
  --preview-file <FILE>                 only with --scan / --detect: write the plan, change nothing
```

Every command checks its command line before it does anything: an unknown option, an option the
command does not take (`--json` on `--pull`, `--preview-file` on `--restore`), a missing or extra
argument, or a `--config` that names no file ends with exit code `2` and changes nothing. To start
a new settings file, point `SAVEVAULT_CONFIG` at it.

Environment: `SAVEVAULT_DATA_DIR` overrides SaveVault's own data directory (default `~/.local/share/save_game_manager`).

Exit codes: `0` done, `1` error, `2` usage error, `3` done but something needs you (a save
conflict, a failed upload, a game that could not be saved, cloud sync switched on without a usable
sign-in, or a public GitHub repository that was not uploaded to), `130` stopped with Ctrl-C.
`--wrap` returns the wrapped game's own exit code (or `3` if the game exited with `0` and pre/post
sync failed or needs attention).
Commands that change the config or the repository wait for a running SaveVault window or another
command to finish first. They all meet at one lock file in SaveVault's data folder, next to the
repository, so a cron job and the desktop session cannot work on it at once, even without
`XDG_RUNTIME_DIR` (a release before this one kept the lock there; both are taken during an upgrade).
Settings are saved as *edits*: a command, or a job in the window, changes only what it changed, so
a game you add, a folder you move or a switch you flip while it runs is kept. Closing the window
during a job waits for the job and closes by itself when it is done.

`--sync*` and `--wrap` stop at the next game on Ctrl-C (what was done is kept, nothing is uploaded,
exit `130`); a second Ctrl-C stops at once. With `--wrap`, a Ctrl-C that ended the game does not
cancel the backup that follows. A closed output (`--sync-all | head`) is ignored: the job finishes
and ends with its own exit code. A settings file written by a newer SaveVault is never changed or
moved aside: every command, and the window, say so and leave it alone.

**Public repositories.** Before saves are uploaded to GitHub, SaveVault asks GitHub whether the
repository is private. A public one is not uploaded to: the backup is made on this PC, `--sync*`
exits with `3`, and the window asks. Confirm in the window, or run once with `--allow-public-repo`;
the answer is kept for that repository. When GitHub cannot be asked (offline, a token without the
right scope) the upload goes ahead with a warning. The same check runs before a restore, a rewritten
history, a deleted snapshot or an import, which upload too: on a public repository they change this PC
only.

**The repository folder.** SaveVault keeps its git repository in one folder (*Settings > Cloud > Local
repository path*; an empty or new folder is what it wants). It refuses a folder that is already a git
repository SaveVault did not make, such as one of your own projects, and a folder with files of yours in
it and no repository at all, such as `~/Documents`: SaveVault commits every file in its folder, even ones
git ignores, uploads them, and puts the folder back to the last snapshot. A `.git` git cannot read is
reported too, never repaired and never swapped for the repository around it. Nothing in such a folder is
committed, reset, cleaned or uploaded, every command that needs it says so (exit code `1`; `--doctor`
warns), and the window shows why next to the path. Repositories older versions made are recognised and
marked.

### Using it from a launcher

`--wrap` makes any launcher keep saves current without the desktop app running. In Steam, set a
game's launch options to:

```text
save_game_manager --wrap "<game name or id>" -- %command%
```

SaveVault brings newer saves from the repository, starts the game, waits for it to close and
takes a snapshot. A sync problem never stops the game from starting; it is reported and `--wrap`
exits with code `3` afterwards if the game exited with `0` (otherwise the game's exit code is kept).

### Keeping the repository small

Snapshots are kept forever by default. *Settings > History size* (or `--compact-history <days>`)
folds everything older than the chosen age into a single starting snapshot. Snapshots you gave
a label always stay, as does everything newer. Before anything changes, the complete history is
written to one file in `history_backups/` next to the repository (`git clone <file>` brings it
back; delete it to actually free the space). With a cloud copy the shortened history replaces
it, and your other PCs switch over on their next sync. A PC that had snapshots it had not uploaded
yet gets them back one by one, on top of the shortened history, with their labels. The history moves
in one step: the new tip, with the note that says it was rewritten, is built first and the branch
is pointed at it at once. A SaveVault that is stopped in the middle (a power cut, a killed window)
leaves the old history or the finished one, and the next job puts the repository folder back to the
last snapshot before it starts. If two PCs rewrote the history on their own, both are told apart:
the later rewrite wins on both, and the other PC's new saves are carried over onto it.

### Several PCs

Edits made on one PC reach the others through the catalog (`sgm_repo_metadata.json`): a label you
change keeps the newest text on every PC, and what you delete (a profile, a game removed together with
its backups, the label or version pin of a snapshot you delete) is deleted on the other PCs too,
instead of coming back from the next PC that still lists it. **Every PC that shares a repository needs
the version of SaveVault that knows this (the release after 1.0.0-rc.4 and newer):** an older one
writes the catalog without the list of what was deleted. A PC that has this version keeps that list
in its own settings and writes it back with its next catalog, so an older PC cannot make it forget;
it cannot make an older PC delete anything, though, and may hand a deleted item back to a PC that
had not yet heard of it, until a PC with this version has synced.
Looking at a shared repository (Import & restore > Shared repository) keeps one copy per address in the
`external_repo_cache` folder of SaveVault's data folder, an exact mirror of that address, never
mixed with another.

### Moving from Ludusavi

The same import is in the app under *Import & restore > Ludusavi backups*.

`--import-ludusavi <folder>` reads a Ludusavi backup folder (plain folders or zip, full and
differential backups) and shows which tracked game each backup belongs to. Importing lays the
newest saves over that game's folders, after a safety zip of what is there, and records a
snapshot. Ludusavi stores the path a file had on the machine that made the backup; SaveVault
matches it to the game's folders here by their trailing folder names, so a backup made on
Windows lands in the right place inside a Proton prefix. Files that fit no tracked folder are
listed and left out. Zip backups compressed with bzip2 or zstd are not readable yet.

---

## Architecture

```mermaid
flowchart TD
    GUI["src/app/ (egui UI, background jobs, KBM UI)"] --> Engine
    CLI["src/cli/ (CLI commands)"] --> Engine
    GUI --> Watcher["src/watcher.rs<br/>process + save-change watcher"]
    GUI --> Detect
    CLI --> Detect
    GUI --> RetroArch["src/retroarch/ · src/kbm/<br/>overrides · launch · mouse-look bridge"]
    CLI --> RetroArch
    Detect["src/detect/<br/>db · template · heuristics · mods · title"] --> Providers["src/providers.rs + src/launchers/<br/>launcher scanning"]
    Engine["src/sync_engine.rs<br/>decide · upload · download · restore"] --> Git["src/git_ops.rs<br/>hardened git wrapper"]
    Engine --> Safety["src/safety.rs<br/>safety zips, archives"]
    Engine --> Chunker["src/chunker.rs<br/>large-file splitting"]
    Engine --> Registry["src/registry.rs<br/>Wine & Windows registry saves"]
    Profiles["src/profiles.rs"] --> Engine
    Trial["src/trial.rs<br/>temporary trials, local checkpoints"] --> Engine
    Trial --> Profiles
    Portability["src/portability.rs + src/ludusavi_import.rs<br/>imports, Ludusavi, reinstate"] --> Engine
    Config["src/config.rs + src/instance.rs<br/>atomic, migrated, secrets apart, job lock"] --> Models["src/models.rs"]
```

| Module | Responsibility |
|---|---|
| `src/app/` | UI: `mod.rs` (state, job system, top bar, dialogs), `games.rs` (list, Overview / Timeline / Profiles / Folders & Mods / Controls & KBM / More), `trial_ui.rs` (temporary trial dialog, active banner, close guard, change log), `job_rules.rs` (what a panicked job and a close request during a job mean), `kbm_ui.rs`, `settings.rs`, `import.rs`, `editor.rs`, `logs.rs`. Every operation runs as a background job on a copy of the configuration. |
| `src/cli/` | Command line: `mod.rs` (`--help`, job locking), `commands.rs` (the table every command is read from: options, arguments, lock, preview, JSON), `console.rs` (printing that survives a closed pipe), `interrupt.rs` (Ctrl-C), `scan.rs`, `status.rs`, `sync.rs` (`--sync*`, `--wrap`, `--pull`), `history.rs`, `import.rs` (`--reinstate`, `--import-ludusavi`), `trial.rs` (`--trial-*` and `--wrap` trial settlement). |
| `src/detect/` | Detection: `db.rs` (ETag download + compact gzip index), `title.rs` (fuzzy matching), `template.rs` (prefix-aware, case-insensitive templates), `heuristics.rs` (smart scan + session learning), `mods.rs` (mod fingerprints), `mod.rs` (orchestration). |
| `src/providers.rs`, `src/launchers/` | Launcher scanning (Steam incl. binary `shortcuts.vdf`, Heroic stores, Legendary, Epic v1/v2, GOG, Lutris, Bottles, Faugus, EA app, Ubisoft Connect, Microsoft Store, Rockstar, Battle.net, Humble; delegates RetroArch to `src/retroarch/`). |
| `src/retroarch/`, `src/kbm/`, `src/bin/retroarch_mkb_bridge.rs` | RetroArch playlist/ROM discovery, core/override resolution, reversible per-game `.cfg`/`.opt` fencing, KBM profile registry, and the Linux `evdev`/`uinput` mouse-look bridge. |
| `src/sync_engine.rs` | Fingerprints, the sync decision table, mirroring, restore + preview, conflicts, cloud catalog, history compaction, health states. |
| `src/git_ops.rs`, `src/git_ops/publish.rs` | Non-interactive git: no hooks / signing / line-ending conversion, nothing that can ask a question, snapshots flushed to disk, a deadline on every call to the remote, credentials via environment and scoped to `github.com`, per-game integration of remote history, history compaction, extraction without touching the working tree; every move of the branch (merge, switch to another PC's rewritten history, compaction, deleting a snapshot) goes through `publish_head`: the whole commit first, then one compare-and-swap. |
| `src/live_files.rs` | The files a save folder holds right now, plus every place that could not be read (kept apart from "no files"). |
| `src/overwrite/` | `LiveOverwrite`, the one way saves are replaced or deleted: refusals, safety zip, atomic writes, deletion only of files a backup holds, the recovery note and its roll-back at the next job. |
| `src/profiles.rs` | Create / switch / rename / delete profiles. |
| `src/trial.rs` | Temporary snapshot trials, dedicated `origin.zip` rollback, local-only checkpoint diffs, startup settlement. |
| `src/safety.rs` | Safety zips with retention (UTC, collision-free names; refused when a place cannot be read); undo from a safety zip; zip / tar extraction that cannot escape its destination, bounded unless the archive lies in SaveVault's own folders. |
| `src/registry.rs` | Per-game Wine/Proton (`user.reg`/`system.reg`) and native Windows registry export/restore. |
| `src/ludusavi_import.rs` | Inspect and import Ludusavi backup folders/zips (full + differential) into tracked games. |
| `src/watcher.rs` | Recognises running games from process command lines; session tracking; periodic save-change polling; says why it stopped. |
| `src/config.rs`, `src/config/edits.rs`, `src/models.rs`, `src/instance.rs` | Data models (`Provider`, `GameId`, `AppConfig`), atomic `0600` config writes, schema migration with secret-redacted backup (a newer schema is refused, never rewritten), credentials in `secrets.json`, `ConfigEdits` (what a job changed, put onto the current settings), cross-process `flock` locks (job lock beside the repository). |
| `src/tombstones.rs` | What was deleted (profile, game, label, version pin) and when, kept in the catalog and in each PC's settings so the other PCs delete it too. |
| `src/remote_guard.rs` | Reads whether the GitHub repository is private before saves are uploaded; refuses a public one unless confirmed. |
| `src/cloud_storage/` | Backups of the whole history in the player's own storage: the `StorageProvider` (signing in) and `BackupStore` (files) ports, packing, retention, checked downloads, an in-memory fake, and `google_drive/` (OAuth with PKCE in the player's browser, resumable uploads). |
| `src/steam_accounts.rs` | Steam3 AccountID / SteamID64 canonicalization, `loginusers.vdf` / `userdata` discovery, and multi-account save subfolder splitting. |
| `src/pattern.rs` | Include / exclude matching (globs, case-insensitive, built-in excludes incl. `.sgm.bak`). |
| `src/chunker.rs`, `src/portability.rs`, `src/save_editor.rs`, `src/auth.rs`, `src/autostart.rs`, `src/theme.rs`, `src/logo.rs` | Large-file splitting, imports and reinstatement, atomic save viewer/editor, GitHub auth, login autostart (AppImage-aware), visuals. |

### Repository layout

```text
sgm_repo_metadata.json                         catalog: games, templates, profiles, labels, what was deleted
steam/elden_ring/…                             main profile, primary save folder
steam/elden_ring/@sgm_roots/config/…           an extra folder of the main profile
steam/elden_ring/@sgm_profiles/mage/…          profile "mage"
steam/elden_ring/@sgm_snapshot.json            mod fingerprint of the snapshot
```

Repositories written by earlier versions are read as-is: nothing is moved.

### Files on disk (Linux; platform equivalents elsewhere)

| Path | Content |
|---|---|
| `~/.config/save_game_manager/config.json` | settings and game list (`0600`) |
| `~/.config/save_game_manager/secrets.json` | GitHub token, credential-bearing custom remote URL and cloud storage sign-in, only if set (`0600`) |
| `~/.config/save_game_manager/retroarch_kbm_profiles.json` | RetroArch KBM profile assignments used by the bridge (only while mouse & keyboard controls are on) |
| `~/.local/share/save_game_manager/plugins/` | installed plugins, the signed list each came from, and their own settings |
| `~/.local/share/save_game_manager/repo` | local snapshot repository |
| `~/.local/share/save_game_manager/safety_backups/` | zips taken before files are replaced |
| `~/.local/share/save_game_manager/history_backups/` | full git bundles written before history compaction |
| `~/.local/share/save_game_manager/cloud_storage/` | a backup while it is being sent, and the last one fetched to restore from |
| `~/.local/share/save_game_manager/detection/` | save location database index |
| `~/.local/share/save_game_manager/registry/` | staged registry exports per game |
| `~/.local/share/save_game_manager/restored_saves/` | default fallback directory when reinstating unmapped games |
| `~/.local/share/save_game_manager/savevault.log` | activity log (rotated at 2 MB on startup) |
| `~/.local/share/save_game_manager/savevault-job.lock` | the job lock, beside the repository (older releases kept it in `$XDG_RUNTIME_DIR`, which is still taken) |
| `$XDG_RUNTIME_DIR/savevault-background.lock` | which window runs automatic work |
| `~/.config/save_game_manager/config.json.lock` | held for the moment the settings are read, changed and written back |

---

## Building

Prerequisites: Rust (`cargo`), `git`, OpenSSH (for SSH key sign-in), and the desktop
OpenGL / X11 / Wayland libraries `eframe` needs. A development build uses the `git` on your
PATH; the release packages bring their own (see below).

```bash
cargo run --release
```

**Signing in to Google Drive** needs an OAuth client, which is not in this repository. A player using a
build without one makes their own and pastes its client ID and secret in *Settings > Cloud* ("Add your
Google key to connect", with buttons to the two Google pages); it is saved on that PC only, the secret
in `secrets.json`, and `--storage-connect` uses it too. A key saved there wins over a built-in one. To
make one, in the
[Google Cloud console](https://console.cloud.google.com/): enable the *Google Drive API*, set up the
consent screen with the scope `.../auth/drive.file`, publish it ("In production"; while it is in
"Testing", Google ends every sign-in after 7 days), and create an OAuth client of the type **Desktop app**
(a "Web application" client is refused). Then set it when you build, or when you run `--storage-connect`:

```bash
SAVEVAULT_GOOGLE_CLIENT_ID=... SAVEVAULT_GOOGLE_CLIENT_SECRET=... cargo build --release
```

The release workflow reads both from the repository secrets of the same names. A desktop client's
secret ends up in every copy of the program, so never use the client of a website or server here.

Packages (each script has `--help`):

```bash
./scripts/build_appimage.sh            # Linux: dist/SaveVault-<version>-<arch>.AppImage
./scripts/build_macos.sh               # macOS: dist/SaveVault-<version>-macos-universal.dmg
pwsh scripts/build_windows.ps1         # Windows: dist/SaveVault-<version>-windows-x86_64.zip
```

The AppImage script checks the desktop file and AppStream metadata with `desktop-file-validate`
and `appstreamcli` when they are installed. Build release AppImages on the oldest Ubuntu LTS in
standard support (22.04 at the time of writing) so they run on older distributions too. It
bundles the few window libraries (xkbcommon, Xcursor, Xi and their helpers) that minimal
systems may lack, so those must be installed where you build; `--help` lists them. With
`zsyncmake` (package `zsync`) installed it also embeds update information and writes a
`.zsync` file next to the AppImage, so AppImageUpdate can fetch newer GitHub releases; release
candidates follow every release, final versions only final ones. The
AppImage does not add itself to the app menu; Settings › "Show SaveVault in the app menu" does
that on request.

Every package includes git, so users need none of their own, and SaveVault always prefers that
copy (`save_game_manager --check-git` shows which git it uses and tests it):

| Package | git | Pinned in |
|---|---|---|
| AppImage | the build system's git (Ubuntu 22.04's on the release runner) with its HTTPS helper and libraries, in `usr/lib/git`; needs `git` and `patchelf` where you build | — |
| Windows zip | MinGit from Git for Windows, in `git\` next to the exe | `$MinGit*` in `scripts/build_windows.ps1` |
| macOS app | git built from the kernel.org source for both processors, in `Contents/Resources/git` (kept in `target/macos-git`) | `GIT_VERSION` / `GIT_SHA256` in `scripts/build_macos.sh` |

Bump the pins (version and SHA-256 together) for git security releases. The AppImage build also
downloads `appimagetool`, pinned to a release and checked against its SHA-256 before it is run
(`APPIMAGETOOL_TAG` / `APPIMAGETOOL_SHA256` in `scripts/build_appimage.sh`; GitHub shows the digest
of each release asset). All release builds use `cargo ... --locked`, so `Cargo.lock` decides which
dependencies go in.

Releases: pushing a tag such as `v1.0.0` (or `v1.0.0-rc.1` for a pre-release) runs
`.github/workflows/release.yml`, which builds all three packages on GitHub Actions, smoke-tests
them (the AppImage also offline under X11, as AppImageHub tests it; each package's bundled
git with no system git reachable) and publishes them as a GitHub release together with a
`SHA256SUMS` file (`sha256sum --check --ignore-missing SHA256SUMS`). Nothing is published unless the
tag matches the version in `Cargo.toml` and `.github/workflows/ci.yml` (format, clippy and the tests
on Linux, Windows and macOS, also run for every push to `main`) passes for the tagged commit. Run by
hand from the Actions tab on a branch, the release workflow builds and smoke-tests without publishing.

## Testing

```bash
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo build --release -p save-notes --target wasm32-unknown-unknown
cargo test --workspace --all-features
```

The workspace is the app, `crates/savevault-plugin-api` (the plugin contract),
`crates/plugin-index` (the plugin list tool) and the plugins in `plugins/`. See
[CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.

198 tests: 137 unit tests next to the code (patterns, templates, database, heuristics, mods,
watcher, archive safety, git helpers and the bundled-git lookup, launchers, RetroArch/KBM + bridge, save editor, Steam
accounts), 1 help check in the mouse-look bridge, 21 in the original integration suite (`tests/integration_tests.rs`), and 39
end-to-end engine tests (`tests/engine_v2_tests.rs`) that run two simulated PCs against a bare git remote: transfer,
conflicts and policies, offline divergence, cloud catalog, reinstall and unplugged-drive cases,
profiles, multi-folder games, mod fingerprints, detection, and config migration.

For UI checks without a screenshot tool: `SAVEVAULT_SCREENSHOT=<file.ppm>` (optionally
`SAVEVAULT_VIEW=games:timeline` and `SAVEVAULT_SELECT=<game id>`) renders the window, writes
the frame and exits.

## Licence

SaveVault is released under the [MIT licence](./LICENSE). It includes material adapted from
Ludusavi and uses the Ludusavi manifest; see [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md).

## Known limits

- Developed and verified on Linux. CI builds and tests SaveVault on Windows and macOS for
  every change (the Wine / Proton tests run on Linux only), but the app itself has not been
  used on a real Windows PC or Mac yet.
- The Windows and macOS downloads are not code-signed: Windows SmartScreen may warn before the
  first start, and on a Mac the app has to be opened with right-click > Open the first time.
- Signing in to GitHub with an SSH key uses the system's OpenSSH (built into Windows 10/11 and
  macOS; minimal Linux systems may need the `openssh` package). Token sign-in needs nothing.
- The app menu entry (Settings > "Show SaveVault in the app menu") exists on Linux only and
  is off until you switch it on.
- The GitHub token and the cloud storage sign-in are stored in a user-only file, not in the OS
  keyring.
- Backups in cloud storage are not encrypted by SaveVault; whoever can open your Drive can read
  them. The Google Drive support is tested against a stand-in server that answers as Google
  documents.
- The save location database cannot know every game; unknown games rely on the smart scan or
  on learning from a play session.
- Registry saves are exported per game from Wine / Proton prefixes (tested) and through the
  Windows `reg` tool on Windows (not yet run on a real Windows install).
- The EA app, Ubisoft Connect and Microsoft Store readers are built from those launchers'
  folder layouts and tested against made-up folders, not real installs. The same holds for the
  Rockstar, Battle.net (`product.db`) and Humble (`config.json`) readers.
- A store name written by a newer SaveVault is read as "Other" by this version, so shared
  configs and repositories stay readable across versions.
- History is only shortened when you ask (Settings > History size, or `--compact-history`).
  Every PC that shares the repository must run a SaveVault version that knows about compaction
  (and, for deletions and edited labels to reach the other PCs, the catalog format 3 of the release
  after 1.0.0-rc.4); an older one would merge the old history back in or hand deleted items back.
- `--wrap` is command-line only.
- Mouse look is Linux-only and relies on RetroArch's `udev` or `sdl2` joypad driver. Keeping the
  virtual pad on port 1 while a real controller is connected needs RetroArch 1.17 or newer.
