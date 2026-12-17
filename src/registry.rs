//! Saves that games keep in the Windows registry.
//!
//! The registry is not a folder, so SaveVault keeps a small *staging folder* per game with the
//! exported keys in it. That folder is tracked like any other save folder (snapshots, restore,
//! profiles and sync all work unchanged). Two extra steps tie it to the real registry:
//!
//! * before a snapshot the wanted keys are exported into the staging folder;
//! * after a restore the staging folder is written back into the registry.
//!
//! Inside a Wine / Proton prefix the registry is the text files `user.reg` and `system.reg`;
//! only the sections under the game's keys are read and replaced, the rest of the file is left
//! byte for byte as it was. On Windows itself the system `reg` tool does the export and import.

use crate::config::{default_data_dir, write_private_atomic};
use crate::files::{FileAccess, write_file_atomically};
use crate::models::{GameEntry, Platform, RootKind, SaveRoot};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Id of the extra root that holds a game's exported registry keys.
pub const REGISTRY_ROOT_ID: &str = "registry";

/// Folder holding `game`'s exported registry keys on this PC.
pub fn staging_dir(game: &GameEntry) -> PathBuf {
    staging_dir_in(&default_data_dir(), game)
}

/// Deletes SaveVault's local registry export staging folder for `game` (never touches the
/// actual Windows / Wine registry). Returns `true` if a staging folder existed and was removed.
pub fn delete_staging_dir(game: &GameEntry) -> Result<bool> {
    let dir = staging_dir(game);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).with_context(|| {
        format!("Failed to remove registry staging {}", dir.display())
    })?;
    Ok(true)
}

fn staging_dir_in(data_dir: &Path, game: &GameEntry) -> PathBuf {
    data_dir.join("registry").join(format!(
        "{}_{}",
        game.provider.slug(),
        game.game_slug
    ))
}

/// The Wine prefix folder (the one containing `user.reg`) for `game`, if it runs in one.
fn wine_prefix(game: &GameEntry) -> Option<PathBuf> {
    let prefix = game.prefix_dir.as_deref()?;
    [prefix.to_path_buf(), prefix.join("pfx")]
        .into_iter()
        .find(|p| p.join("user.reg").is_file())
}

/// True when this PC has a registry SaveVault can read for `game`.
pub fn supported(game: &GameEntry) -> bool {
    wine_prefix(game).is_some()
        || (Platform::current() == Platform::Windows && game.prefix_dir.is_none())
}

/// True when `game` has registry keys to look after and somewhere to read them from.
pub fn is_active(game: &GameEntry) -> bool {
    !game.registry_keys.is_empty() && supported(game)
}

/// Makes sure a game with registry keys tracks its staging folder: as the only save location
/// when the game has no save files at all, otherwise as an extra folder next to them.
pub fn ensure_registry_root(game: &mut GameEntry) {
    if !is_active(game) {
        return;
    }
    let staging = staging_dir(game);
    if game.save_dir.as_os_str().is_empty() {
        game.save_dir = staging;
        return;
    }
    if game.save_dir == staging {
        return;
    }
    match game
        .extra_roots
        .iter_mut()
        .find(|r| r.id == REGISTRY_ROOT_ID)
    {
        Some(root) => root.path = staging,
        None => game.extra_roots.push(SaveRoot {
            id: REGISTRY_ROOT_ID.to_string(),
            label: "Registry".to_string(),
            kind: RootKind::Saves,
            path: staging,
            include: Vec::new(),
            exclude: Vec::new(),
            enabled: true,
            shared_across_profiles: false,
            // The staging folder is local to each PC; other PCs build their own.
            template: None,
            steam_account_id: None,
        }),
    }
}

// ---- Wine registry files ----------------------------------------------------------------

/// One `[key] timestamp` block of a Wine registry file, kept verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    /// Key path with single backslashes, e.g. `Software\Vendor\Game`.
    key: String,
    /// The block exactly as written, without the blank line that ends it.
    lines: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WineRegFile {
    header: Vec<String>,
    sections: Vec<Section>,
}

fn parse_wine_reg(text: &str) -> WineRegFile {
    let mut file = WineRegFile::default();
    let mut current: Option<Section> = None;
    for line in text.lines() {
        if line.starts_with('[') {
            if let Some(done) = current.take() {
                file.sections.push(done);
            }
            let key =
                line[1..line.rfind(']').unwrap_or(line.len())].replace("\\\\", "\\");
            current = Some(Section {
                key,
                lines: vec![line.to_string()],
            });
        } else if let Some(section) = current.as_mut() {
            if line.trim().is_empty() {
                file.sections
                    .push(current.take().expect("section in progress"));
            } else {
                section.lines.push(line.to_string());
            }
        } else {
            file.header.push(line.to_string());
        }
    }
    if let Some(done) = current {
        file.sections.push(done);
    }
    while file.header.last().is_some_and(|l| l.trim().is_empty()) {
        file.header.pop();
    }
    file
}

fn render_sections(sections: &[Section]) -> String {
    let mut out = String::new();
    for section in sections {
        for line in &section.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn render_wine_reg(file: &WineRegFile) -> String {
    let mut out = file.header.join("\n");
    out.push_str("\n\n");
    out.push_str(&render_sections(&file.sections));
    out
}

/// Splits a manifest key (`HKEY_CURRENT_USER/Software/Vendor/Game`) into the Wine hive file
/// that holds it and the key paths to look for inside (including the 32-bit redirect).
fn wine_targets(key: &str) -> Option<(&'static str, Vec<String>)> {
    let unified = key.replace('/', "\\");
    let (hive, rest) = unified.split_once('\\')?;
    let file = match hive.to_ascii_uppercase().as_str() {
        "HKEY_CURRENT_USER" | "HKCU" => "user.reg",
        "HKEY_LOCAL_MACHINE" | "HKLM" => "system.reg",
        _ => return None,
    };
    let rest = rest.trim_matches('\\').to_string();
    if rest.is_empty() {
        return None;
    }
    let mut paths = vec![rest.clone()];
    if let Some(tail) = strip_prefix_ci(&rest, "Software\\")
        && strip_prefix_ci(tail, "Wow6432Node\\").is_none()
    {
        paths.push(format!("Software\\Wow6432Node\\{tail}"));
    }
    Some((file, paths))
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    // `get` is None when the cut would fall inside a letter outside ASCII.
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// True when `section_key` is `wanted` itself or one of its sub-keys.
fn under_key(section_key: &str, wanted: &str) -> bool {
    match strip_prefix_ci(section_key, wanted) {
        Some(rest) => rest.is_empty() || rest.starts_with('\\'),
        None => false,
    }
}

/// Key paths of `game` that live in hive file `hive` ("user.reg" / "system.reg").
fn wanted_in_hive(game: &GameEntry, hive: &str) -> Vec<String> {
    game.registry_keys
        .iter()
        .filter_map(|k| wine_targets(k))
        .filter(|(file, _)| *file == hive)
        .flat_map(|(_, paths)| paths)
        .collect()
}

const WINE_HIVES: [&str; 2] = ["user.reg", "system.reg"];

/// Reads a registry file. One that is not there is `None`; one that cannot be read is an
/// error, because it must never pass for "no keys".
fn read_registry_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => {
            Err(err).with_context(|| format!("Failed to read {}", path.display()))
        }
    }
}

fn export_from_wine(game: &GameEntry, prefix: &Path, staging: &Path) -> Result<bool> {
    let mut changed = false;
    for hive in WINE_HIVES {
        let wanted = wanted_in_hive(game, hive);
        let target = staging.join(format!("{hive}.sections"));
        let text = if wanted.is_empty() {
            String::new()
        } else {
            let Some(raw) = read_registry_text(&prefix.join(hive))? else {
                continue; // that file is not there: what was exported earlier stays
            };
            let found: Vec<Section> = parse_wine_reg(&raw)
                .sections
                .into_iter()
                .filter(|s| wanted.iter().any(|w| under_key(&s.key, w)))
                .collect();
            render_sections(&found)
        };
        let existing = fs::read_to_string(&target).ok();
        if text.is_empty() {
            if existing.is_some() {
                fs::remove_file(&target)?;
                changed = true;
            }
        } else if existing.as_deref() != Some(text.as_str()) {
            fs::create_dir_all(staging)?;
            write_private_atomic(&target, text.as_bytes())?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Puts the game's keys of a snapshot back into the prefix's registry files. A file the
/// snapshot has no export of (a snapshot made on Windows has none) is left exactly as it is.
fn import_into_wine(game: &GameEntry, prefix: &Path, staging: &Path) -> Result<usize> {
    let mut written = 0usize;
    for hive in WINE_HIVES {
        let wanted = wanted_in_hive(game, hive);
        if wanted.is_empty() {
            continue;
        }
        let hive_path = prefix.join(hive);
        let Some(raw) = read_registry_text(&hive_path)? else {
            continue;
        };
        let exported_path = staging.join(format!("{hive}.sections"));
        let Some(exported) = read_registry_text(&exported_path)? else {
            continue;
        };
        let exported = parse_wine_reg(&exported).sections;
        let mut file = parse_wine_reg(&raw);
        let before = file.sections.clone();
        // Replace the game's keys as a whole so values removed in the snapshot go away too,
        // and never touch anything outside them.
        file.sections
            .retain(|s| !wanted.iter().any(|w| under_key(&s.key, w)));
        file.sections.extend(
            exported
                .into_iter()
                .filter(|s| wanted.iter().any(|w| under_key(&s.key, w))),
        );
        if file.sections == before {
            continue;
        }
        let rendered = render_wine_reg(&file);
        write_file_atomically(
            &hive_path,
            rendered.as_bytes(),
            FileAccess::KeepExisting,
        )
        .with_context(|| format!("Failed to update {}", hive_path.display()))?;
        written += 1;
    }
    Ok(written)
}

// ---- Windows registry ---------------------------------------------------------------------

fn windows_key_variants(key: &str) -> Vec<String> {
    let unified = key.replace('/', "\\");
    let mut out = vec![unified.clone()];
    if let Some((hive, rest)) = unified.split_once('\\')
        && let Some(tail) = strip_prefix_ci(rest, "Software\\")
        && strip_prefix_ci(tail, "Wow6432Node\\").is_none()
    {
        out.push(format!("{hive}\\Software\\Wow6432Node\\{tail}"));
    }
    out
}

fn windows_file_name(key: &str) -> String {
    let safe: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{safe}.reg")
}

fn export_from_windows(game: &GameEntry, staging: &Path) -> Result<bool> {
    fs::create_dir_all(staging)?;
    let mut changed = false;
    for key in game
        .registry_keys
        .iter()
        .flat_map(|k| windows_key_variants(k))
    {
        let target = staging.join(windows_file_name(&key));
        let tmp = target.with_extension("reg.sgm_tmp");
        let exported = Command::new("reg")
            .args(["export", &key])
            .arg(&tmp)
            .arg("/y")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("Failed to run the Windows `reg` tool")?
            .success();
        if exported {
            let fresh = fs::read(&tmp)?;
            if fs::read(&target).ok().as_deref() != Some(fresh.as_slice()) {
                fs::rename(&tmp, &target)?;
                changed = true;
            } else {
                let _ = fs::remove_file(&tmp);
            }
        } else {
            // `reg` says nothing about why: the key may not exist (yet), or it could not be
            // read. Either way what was exported before stays.
            let _ = fs::remove_file(&tmp);
            tracing::warn!(key = %key, "`reg export` did not export the key; its earlier export was kept");
        }
    }
    Ok(changed)
}

fn import_into_windows(game: &GameEntry, staging: &Path) -> Result<usize> {
    let mut written = 0usize;
    for key in game
        .registry_keys
        .iter()
        .flat_map(|k| windows_key_variants(k))
    {
        let file = staging.join(windows_file_name(&key));
        if !file.is_file() {
            continue;
        }
        let status = Command::new("reg")
            .arg("import")
            .arg(&file)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("Failed to run the Windows `reg` tool")?;
        if !status.success() {
            bail!("Windows refused to import {}", file.display());
        }
        written += 1;
    }
    Ok(written)
}

// ---- Entry points -------------------------------------------------------------------------

/// Stamp of the registry files a Wine export was made from, to skip re-reading unchanged ones.
fn wine_source_stamp(prefix: &Path) -> String {
    WINE_HIVES
        .iter()
        .map(|hive| {
            fs::metadata(prefix.join(hive))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos().to_string())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// How much work a registry export may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportEffort {
    /// Only where a change shows without reading the registry (a Wine prefix's files).
    OnlyIfCheap,
    /// Always export; runs right before a snapshot.
    Full,
}

/// Brings the staging folder up to date with the real registry. Returns true when the export
/// changed.
pub fn refresh_export(game: &GameEntry, effort: ExportEffort) -> Result<bool> {
    if !is_active(game) {
        return Ok(false);
    }
    refresh_export_in(game, &staging_dir(game), effort)
}

fn refresh_export_in(
    game: &GameEntry,
    staging: &Path,
    effort: ExportEffort,
) -> Result<bool> {
    if let Some(prefix) = wine_prefix(game) {
        // Kept outside the staging folder so it never becomes part of a snapshot.
        let stamp_file = staging.with_extension("stamp");
        let stamp = format!(
            "{}|{}",
            wine_source_stamp(&prefix),
            game.registry_keys.join(";")
        );
        if fs::read_to_string(&stamp_file).ok().as_deref() == Some(stamp.as_str()) {
            return Ok(false);
        }
        let changed = export_from_wine(game, &prefix, staging)?;
        if let Some(parent) = stamp_file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&stamp_file, stamp)?;
        return Ok(changed);
    }
    if effort == ExportEffort::OnlyIfCheap {
        return Ok(false);
    }
    export_from_windows(game, staging)
}

/// Writes the staging folder back into the real registry after a restore. Returns how many
/// registry files or keys were updated.
pub fn apply_to_registry(game: &GameEntry) -> Result<usize> {
    if !is_active(game) {
        return Ok(0);
    }
    apply_to_registry_from(game, &staging_dir(game))
}

fn apply_to_registry_from(game: &GameEntry, staging: &Path) -> Result<usize> {
    if let Some(prefix) = wine_prefix(game) {
        let written = import_into_wine(game, &prefix, staging)?;
        // The prefix now matches the staging folder; do not re-export it as a "change".
        let stamp = format!(
            "{}|{}",
            wine_source_stamp(&prefix),
            game.registry_keys.join(";")
        );
        let _ = fs::write(staging.with_extension("stamp"), stamp);
        return Ok(written);
    }
    import_into_windows(game, staging)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use tempfile::TempDir;

    const USER_REG: &str = r#"WINE REGISTRY Version 2
;; All keys relative to \\User\\S-1-5-21-0-0-0-1000

#arch=win64

[Software\\OtherVendor\\Tool] 1700000001
#time=1da0000000000aa
"Setting"="keep me"

[Software\\Vendor\\Game] 1700000002
#time=1da0000000000bb
"Progress"=dword:00000007
@="default value"

[Software\\Vendor\\Game\\Slots] 1700000003
#time=1da0000000000cc
"Slot1"=hex:01,02,\
  03,04

[Software\\Vendor\\GameTwo] 1700000004
"Unrelated"="stays"

"#;

    fn game_in_prefix(prefix: &Path) -> GameEntry {
        GameEntry {
            id: "steam:reg_game".into(),
            name: "Reg Game".into(),
            game_slug: "reg_game".into(),
            provider: Provider::Steam,
            prefix_dir: Some(prefix.to_path_buf()),
            registry_keys: vec!["HKEY_CURRENT_USER/Software/Vendor/Game".into()],
            ..Default::default()
        }
    }

    #[test]
    fn wine_registry_files_round_trip_unchanged() {
        let parsed = parse_wine_reg(USER_REG);
        assert_eq!(parsed.sections.len(), 4);
        assert_eq!(parsed.sections[1].key, "Software\\Vendor\\Game");
        assert_eq!(
            parsed.sections[2].lines.len(),
            4,
            "continuation lines stay with their value"
        );
        assert_eq!(render_wine_reg(&parsed), USER_REG);
    }

    #[test]
    fn only_the_games_keys_are_exported_and_restored() {
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("pfx");
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("user.reg"), USER_REG).unwrap();
        let game = game_in_prefix(&prefix);
        let staging = tmp.path().join("staging");
        assert!(is_active(&game));

        assert!(refresh_export_in(&game, &staging, ExportEffort::Full).unwrap());
        let exported = fs::read_to_string(staging.join("user.reg.sections")).unwrap();
        assert!(exported.contains("\"Progress\"=dword:00000007"));
        assert!(
            exported.contains("[Software\\\\Vendor\\\\Game\\\\Slots]"),
            "sub-keys are included"
        );
        assert!(!exported.contains("OtherVendor") && !exported.contains("GameTwo"));
        // Nothing changed in the prefix: the next look costs no work and reports no change.
        assert!(
            !refresh_export_in(&game, &staging, ExportEffort::OnlyIfCheap).unwrap()
        );

        // The game then overwrites its progress and drops a slot, and some other program
        // changes its own key.
        let played = USER_REG
            .replace("dword:00000007", "dword:00000063")
            .replace("\"Slot1\"=hex:01,02,\\\n  03,04\n", "")
            .replace("keep me", "changed by the other program");
        fs::write(prefix.join("user.reg"), &played).unwrap();

        // Restoring the snapshot puts the game's keys back exactly, and nothing else.
        assert_eq!(apply_to_registry_from(&game, &staging).unwrap(), 1);
        let restored = fs::read_to_string(prefix.join("user.reg")).unwrap();
        assert!(restored.contains("\"Progress\"=dword:00000007"));
        assert!(restored.contains("\"Slot1\"=hex:01,02,\\\n  03,04"));
        assert!(
            restored.contains("changed by the other program"),
            "other keys are not rolled back"
        );
        assert!(
            restored.contains("\"Unrelated\"=\"stays\""),
            "a key that only shares a name prefix is untouched"
        );
        assert!(restored.starts_with("WINE REGISTRY Version 2\n"));
        // Restoring again changes nothing.
        assert_eq!(apply_to_registry_from(&game, &staging).unwrap(), 0);
    }

    #[test]
    fn thirty_two_bit_keys_and_both_hives_are_found() {
        assert_eq!(
            wine_targets("HKEY_LOCAL_MACHINE/SOFTWARE/Vendor/Game"),
            Some((
                "system.reg",
                vec![
                    "SOFTWARE\\Vendor\\Game".to_string(),
                    "Software\\Wow6432Node\\Vendor\\Game".to_string()
                ]
            ))
        );
        assert_eq!(
            wine_targets("HKEY_CURRENT_USER/Software/A").unwrap().0,
            "user.reg"
        );
        assert_eq!(wine_targets("HKEY_USERS/x"), None);
        assert!(under_key(
            "software\\vendor\\game\\slots",
            "Software\\Vendor\\Game"
        ));
        assert!(!under_key(
            "Software\\Vendor\\GameTwo",
            "Software\\Vendor\\Game"
        ));
    }

    #[test]
    fn a_game_without_save_files_uses_the_staging_folder_as_its_save_location() {
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("pfx");
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("user.reg"), USER_REG).unwrap();

        let mut registry_only = game_in_prefix(&prefix);
        ensure_registry_root(&mut registry_only);
        assert_eq!(registry_only.save_dir, staging_dir(&registry_only));
        assert!(registry_only.extra_roots.is_empty());

        let mut with_files = game_in_prefix(&prefix);
        with_files.save_dir = tmp.path().join("saves");
        ensure_registry_root(&mut with_files);
        ensure_registry_root(&mut with_files);
        assert_eq!(with_files.extra_roots.len(), 1, "added once");
        assert_eq!(with_files.extra_roots[0].id, REGISTRY_ROOT_ID);

        // No prefix on Linux (a native game): nothing to read, nothing is added.
        let mut native = game_in_prefix(&prefix);
        native.prefix_dir = None;
        if Platform::current() != Platform::Windows {
            ensure_registry_root(&mut native);
            assert!(native.save_dir.as_os_str().is_empty());
        }
    }

    /// A prefix with the standard test registry, and a staging folder beside it.
    fn prefix_and_staging(tmp: &Path) -> (GameEntry, PathBuf) {
        let prefix = tmp.join("pfx");
        fs::create_dir_all(&prefix).unwrap();
        fs::write(prefix.join("user.reg"), USER_REG).unwrap();
        (game_in_prefix(&prefix), tmp.join("staging"))
    }

    #[test]
    fn a_snapshot_made_on_windows_leaves_the_keys_of_a_wine_prefix_alone() {
        let tmp = TempDir::new().unwrap();
        let (game, staging) = prefix_and_staging(tmp.path());
        // Windows exports one `.reg` per key; there is no `user.reg.sections` in it.
        fs::create_dir_all(&staging).unwrap();
        fs::write(
            staging.join("HKEY_CURRENT_USER_Software_Vendor_Game.reg"),
            "Windows Registry Editor Version 5.00\r\n",
        )
        .unwrap();

        let written = apply_to_registry_from(&game, &staging).unwrap();

        assert_eq!(written, 0);
        let hive =
            fs::read_to_string(game.prefix_dir.unwrap().join("user.reg")).unwrap();
        assert_eq!(hive, USER_REG, "not a byte of the prefix changed");
    }

    #[test]
    fn the_wine_registry_is_replaced_whole_and_keeps_its_permissions() {
        let tmp = TempDir::new().unwrap();
        let (game, staging) = prefix_and_staging(tmp.path());
        assert!(refresh_export_in(&game, &staging, ExportEffort::Full).unwrap());
        let hive = game.prefix_dir.clone().unwrap().join("user.reg");
        fs::write(&hive, USER_REG.replace("dword:00000007", "dword:00000063")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hive, fs::Permissions::from_mode(0o640)).unwrap();
        }

        assert_eq!(apply_to_registry_from(&game, &staging).unwrap(), 1);

        assert!(
            fs::read_to_string(&hive)
                .unwrap()
                .contains("dword:00000007")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&hive).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o640);
        }
        let leftovers: Vec<_> = fs::read_dir(hive.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with("sgm_tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_registry_file_that_cannot_be_read_is_an_error_not_an_absence_of_keys() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let (game, staging) = prefix_and_staging(tmp.path());
        assert!(refresh_export_in(&game, &staging, ExportEffort::Full).unwrap());
        let exported = staging.join("user.reg.sections");
        let before = fs::read_to_string(&exported).unwrap();
        let hive = game.prefix_dir.clone().unwrap().join("user.reg");
        fs::set_permissions(&hive, fs::Permissions::from_mode(0o000)).unwrap();
        let enforced = fs::read(&hive).is_err();

        let export =
            export_from_wine(&game, game.prefix_dir.as_deref().unwrap(), &staging);
        let import = apply_to_registry_from(&game, &staging);
        fs::set_permissions(&hive, fs::Permissions::from_mode(0o644)).unwrap();

        if enforced {
            assert!(export.is_err(), "{export:?}");
            assert!(import.is_err(), "{import:?}");
            assert_eq!(fs::read_to_string(&exported).unwrap(), before);
        }
    }

    #[test]
    fn a_key_with_letters_outside_ascii_does_not_panic() {
        assert_eq!(
            strip_prefix_ci(
                "\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}",
                "Software\\"
            ),
            None
        );
        assert!(!under_key(
            "\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}",
            "Software\\Game"
        ));
        assert_eq!(
            wine_targets("HKEY_CURRENT_USER/\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}\u{c0}/Game")
                .map(|(file, _)| file),
            Some("user.reg")
        );
    }
}
