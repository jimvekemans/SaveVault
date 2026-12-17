//! Safety backups and archive handling.
//!
//! Before SaveVault overwrites or removes live save files (restoring a snapshot, switching
//! profile, downloading newer cloud saves, importing a file) it zips the current files into a
//! local safety folder so any such action can be undone. Also hosts the zip / tar readers
//! used for imports, which never write outside their destination.

use crate::chunker::normalize_rel_path;
use crate::live_files::gather_live_files;
use crate::models::GameId;
use crate::models::{AppConfig, GameEntry, SaveRoot};
use crate::overwrite::{
    Leftovers, LiveOverwrite, OverwriteReason, RootContent, RunningGames,
};
use crate::sync_engine::root_filter_from;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const BACKUP_INFO_FILE: &str = "savevault_backup.json";

/// Typed errors returned when unpacking or verifying save archives.
#[derive(Debug, thiserror::Error)]
pub enum SafetyError {
    #[error("Archive exceeds entry limit ({limit} entries): {archive}")]
    EntryLimitExceeded { archive: PathBuf, limit: usize },
    #[error("Archive entry '{entry}' exceeds single-file limit ({limit} bytes)")]
    FileSizeExceeded { entry: String, limit: u64 },
    #[error(
        "Archive exceeds total extracted byte limit ({limit} bytes) at entry '{entry}'"
    )]
    TotalSizeExceeded { entry: String, limit: u64 },
    #[error(
        "{path} cannot be read ({reason}), so it cannot be copied into a safety backup. Check its permissions"
    )]
    Unreadable { path: PathBuf, reason: String },
}

/// Bounds enforced when extracting untrusted `.zip` or `.tar*` archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_entries: 20_000,
            max_file_bytes: 512 * 1024 * 1024,
            max_total_bytes: 4 * 1024 * 1024 * 1024,
        }
    }
}

impl ArchiveLimits {
    /// No bound at all: for archives SaveVault wrote itself.
    pub const fn unbounded() -> Self {
        Self {
            max_entries: usize::MAX,
            max_file_bytes: u64::MAX,
            max_total_bytes: u64::MAX,
        }
    }
}

/// How far an archive is believed about its own size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveTrust {
    /// A zip SaveVault wrote into its own folders: a game with many files or one huge file
    /// must still be restorable, so no limit applies.
    OwnBackup,
    /// Anything that came from elsewhere: bounded by [`ArchiveLimits::default`].
    Untrusted,
}

impl ArchiveTrust {
    /// Decided by where the file lies (SaveVault's safety backup and trial folders), never by
    /// what the archive says about itself: anyone can put a `savevault_backup.json` in a zip.
    pub fn of(config: &AppConfig, archive: &Path) -> Self {
        let Ok(archive) = fs::canonicalize(archive) else {
            return ArchiveTrust::Untrusted;
        };
        let own_folders = [safety_root(config), crate::trial::trials_root(config)];
        let inside_own_folder = own_folders
            .iter()
            .filter_map(|folder| fs::canonicalize(folder).ok())
            .any(|folder| archive.starts_with(folder));
        if inside_own_folder {
            ArchiveTrust::OwnBackup
        } else {
            ArchiveTrust::Untrusted
        }
    }

    fn limits(self) -> ArchiveLimits {
        match self {
            ArchiveTrust::OwnBackup => ArchiveLimits::unbounded(),
            ArchiveTrust::Untrusted => ArchiveLimits::default(),
        }
    }
}

fn copy_bounded(
    reader: &mut impl Read,
    writer: &mut impl Write,
    entry_name: &str,
    total_written: &mut u64,
    limits: ArchiveLimits,
) -> Result<u64> {
    let remaining_total = limits.max_total_bytes.saturating_sub(*total_written);
    let mut buf = [0u8; 64 * 1024];
    let mut file_bytes = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let next_file = file_bytes.saturating_add(n as u64);
        if next_file > limits.max_file_bytes {
            return Err(SafetyError::FileSizeExceeded {
                entry: entry_name.to_string(),
                limit: limits.max_file_bytes,
            }
            .into());
        }
        if next_file > remaining_total {
            return Err(SafetyError::TotalSizeExceeded {
                entry: entry_name.to_string(),
                limit: limits.max_total_bytes,
            }
            .into());
        }
        writer.write_all(&buf[..n])?;
        file_bytes = next_file;
    }
    *total_written = total_written.saturating_add(file_bytes);
    Ok(file_bytes)
}

fn copy_entry_to_file_bounded(
    reader: &mut impl Read,
    target: &Path,
    entry_name: &str,
    total_written: &mut u64,
    limits: ArchiveLimits,
) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let write_res = (|| -> Result<()> {
        let mut out = File::create(target)
            .with_context(|| format!("Failed to write {}", target.display()))?;
        copy_bounded(reader, &mut out, entry_name, total_written, limits)?;
        out.flush()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(target);
    }
    write_res
}

/// Description stored inside every safety backup / exported bundle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupInfo {
    pub game_id: GameId,
    pub game_name: String,
    #[serde(default)]
    pub profile: String,
    pub created_at: DateTime<Utc>,
    pub reason: String,
    #[serde(default)]
    pub machine: String,
    /// Root ids contained in the archive.
    #[serde(default)]
    pub roots: Vec<String>,
}

/// One safety backup on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyBackup {
    pub path: PathBuf,
    pub created: DateTime<Local>,
    pub reason: String,
    pub bytes: u64,
}

/// Folder that holds safety backups (next to the local repository clone).
pub fn safety_root(config: &AppConfig) -> PathBuf {
    config
        .local_repo_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.local_repo_path.clone())
        .join("safety_backups")
}

fn game_safety_dir(config: &AppConfig, game: &GameEntry) -> PathBuf {
    safety_root(config).join(game.id.as_str().replace([':', '/', '\\'], "_"))
}

fn slug(text: &str) -> String {
    let s: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    s.split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn zip_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true)
}

/// A file the exclude rules would leave out of a zip, that goes in anyway because something is
/// about to replace it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraFile {
    pub root_id: String,
    /// Path below the root.
    pub rel: PathBuf,
}

/// What goes into a zip: the files of `roots` the rules accept, plus `extras`.
pub struct ZipSource<'a> {
    pub roots: &'a [SaveRoot],
    pub game_excludes: &'a [String],
    pub global_excludes: &'a [String],
    pub extras: &'a [ExtraFile],
}

/// Writes the files of `roots` into a zip at `dst` (layout `<root id>/<relative path>`).
/// Returns the number of files written.
pub fn write_roots_zip(
    dst: &Path,
    roots: &[SaveRoot],
    game_excludes: &[String],
    global_excludes: &[String],
    info: &BackupInfo,
) -> Result<usize> {
    let source = ZipSource {
        roots,
        game_excludes,
        global_excludes,
        extras: &[],
    };
    write_zip(dst, &source, info)
}

/// [`write_roots_zip`] for a [`ZipSource`] that also names files the rules leave out.
pub fn write_zip(
    dst: &Path,
    source: &ZipSource<'_>,
    info: &BackupInfo,
) -> Result<usize> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".savevault-")
        .suffix(".zip.part")
        .tempfile_in(parent)
        .with_context(|| {
            format!("Failed to create temporary archive in {}", parent.display())
        })?;
    let mut count = 0usize;
    {
        let mut zip = ZipWriter::new(BufWriter::new(tmp.as_file_mut()));
        let mut info = info.clone();
        info.roots = source.roots.iter().map(|r| r.id.clone()).collect();
        zip.start_file(BACKUP_INFO_FILE, zip_options())?;
        zip.write_all(serde_json::to_string_pretty(&info)?.as_bytes())?;

        let mut written: BTreeSet<String> = BTreeSet::new();
        for root in source.roots {
            let filter =
                root_filter_from(root, source.game_excludes, source.global_excludes);
            let live = gather_live_files(root, &filter);
            // A zip that silently lacks a file would let the caller delete or replace that file
            // as if it were safe.
            if let Some(place) = live.unreadable.first() {
                return Err(SafetyError::Unreadable {
                    path: place.path.clone(),
                    reason: place.reason.clone(),
                }
                .into());
            }
            for rel in live.files {
                count += add_to_zip(&mut zip, root, &rel, &mut written)?;
            }
        }
        for extra in source.extras {
            if let Some(root) = source.roots.iter().find(|r| r.id == extra.root_id) {
                count += add_to_zip(&mut zip, root, &extra.rel, &mut written)?;
            }
        }
        zip.finish()?.flush()?;
    }
    if count == 0 {
        return Ok(0);
    }
    tmp.persist(dst)
        .map_err(|err| err.error)
        .with_context(|| format!("Failed to save archive {}", dst.display()))?;
    Ok(count)
}

/// Adds one file of `root` to the zip unless it is in already. A file that is gone is skipped;
/// one that cannot be read is an error. Returns how many files went in.
fn add_to_zip(
    zip: &mut ZipWriter<BufWriter<&mut File>>,
    root: &SaveRoot,
    rel: &Path,
    written: &mut BTreeSet<String>,
) -> Result<usize> {
    let name = format!("{}/{}", root.id, normalize_rel_path(rel));
    if written.contains(&name) {
        return Ok(0);
    }
    let src = root.path.join(rel);
    let mut file = match File::open(&src) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            return Err(SafetyError::Unreadable {
                path: src,
                reason: crate::live_files::plain_reason(&err),
            }
            .into());
        }
    };
    zip.start_file(name.clone(), zip_options())?;
    io::copy(&mut file, zip)?;
    written.insert(name);
    Ok(1)
}

/// Layout of the time stamp that starts a safety backup's file name: UTC down to the
/// millisecond, so names sort in the order the backups were made.
const STAMP_FORMAT: &str = "%Y%m%d-%H%M%S%3f";

/// `20261217-135054216Z_before-restore.zip`, or `...Z-2_...` when that name is taken. Backups
/// made before the stamp was UTC carry no `Z` and the local time of that PC.
fn safety_file_name(taken_at: DateTime<Utc>, reason: &str, attempt: u32) -> String {
    let stamp = taken_at.format(STAMP_FORMAT);
    let counter = if attempt <= 1 {
        String::new()
    } else {
        format!("-{attempt}")
    };
    format!("{stamp}Z{counter}_{}.zip", slug(reason))
}

fn unused_safety_path(dir: &Path, taken_at: DateTime<Utc>, reason: &str) -> PathBuf {
    (1u32..)
        .map(|attempt| dir.join(safety_file_name(taken_at, reason, attempt)))
        .find(|path| !path.exists())
        .expect("an unused name exists")
}

/// When a safety backup was made, from its name (any era), else from the file's own time.
fn taken_at(path: &Path) -> Option<DateTime<Utc>> {
    let stem = path.file_stem()?.to_str()?;
    let stamp = stem.split('_').next()?;
    let (digits, utc) = match stamp.split_once('Z') {
        Some((digits, _counter)) => (digits, true),
        None => (stamp, false),
    };
    let naive = NaiveDateTime::parse_from_str(digits, STAMP_FORMAT).ok()?;
    if utc {
        Some(Utc.from_utc_datetime(&naive))
    } else {
        Local
            .from_local_datetime(&naive)
            .earliest()
            .map(|local| local.with_timezone(&Utc))
    }
}

/// Oldest first; names that cannot be read as a time fall back to the file's modified time.
fn chronological_key(path: &Path) -> (DateTime<Utc>, PathBuf) {
    let when = taken_at(path)
        .or_else(|| {
            fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
                .map(DateTime::<Utc>::from)
        })
        .unwrap_or_default();
    (when, path.to_path_buf())
}

/// What a safety backup covers besides the files its rules accept.
pub struct SafetyCover {
    pub roots: Vec<SaveRoot>,
    pub extras: Vec<ExtraFile>,
}

/// Zips the game's live files for the active profile. Returns `None` when there is nothing
/// to protect. Old backups beyond `safety_backup_keep` are pruned.
pub fn create_safety_backup(
    config: &AppConfig,
    game: &GameEntry,
    reason: &str,
) -> Result<Option<PathBuf>> {
    let cover = SafetyCover {
        roots: game.active_roots(),
        extras: Vec::new(),
    };
    create_safety_backup_covering(config, game, reason, &cover)
}

/// [`create_safety_backup`] for the folders and extra files of `cover`: the files about to be
/// replaced go into the zip whatever the exclude rules say.
pub fn create_safety_backup_covering(
    config: &AppConfig,
    game: &GameEntry,
    reason: &str,
    cover: &SafetyCover,
) -> Result<Option<PathBuf>> {
    if !config.safety_backups {
        return Ok(None);
    }
    let roots: Vec<SaveRoot> = cover
        .roots
        .iter()
        .filter(|r| r.path.is_dir())
        .cloned()
        .collect();
    if roots.is_empty() {
        return Ok(None);
    }
    let dir = game_safety_dir(config, game);
    let now = Utc::now();
    let dst = unused_safety_path(&dir, now, reason);
    let info = BackupInfo {
        game_id: game.id.clone(),
        game_name: game.name.clone(),
        profile: game.active_profile.clone(),
        created_at: now,
        reason: reason.to_string(),
        machine: config.machine_name.clone(),
        roots: Vec::new(),
    };
    let source = ZipSource {
        roots: &roots,
        game_excludes: &game.exclude_globs,
        global_excludes: &config.global_exclude_globs,
        extras: &cover.extras,
    };
    if write_zip(&dst, &source, &info)? == 0 {
        return Ok(None);
    }
    // The backup just made is the one being relied on: it is never the one pruned.
    let mut kept = crate::overwrite::zips_kept_by_notes(config);
    kept.insert(dst.clone());
    prune_safety_backups(&dir, config.safety_backup_keep.max(1) as usize, &kept);
    Ok(Some(dst))
}

/// Removes the oldest backups beyond `keep`, except those in `kept` (the one just made, and
/// those a recovery note still points to).
fn prune_safety_backups(dir: &Path, keep: usize, kept: &BTreeSet<PathBuf>) {
    let mut zips: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("zip"))
        .collect();
    zips.sort_by_cached_key(|zip| chronological_key(zip));
    while zips.len() > keep {
        let Some(oldest) = zips.iter().position(|zip| !kept.contains(zip)) else {
            break;
        };
        let _ = fs::remove_file(zips.remove(oldest));
    }
}

/// Lists a game's safety backups, newest first.
pub fn list_safety_backups(config: &AppConfig, game: &GameEntry) -> Vec<SafetyBackup> {
    let mut out: Vec<SafetyBackup> = fs::read_dir(game_safety_dir(config, game))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("zip") {
                return None;
            }
            let meta = e.metadata().ok()?;
            let stem = path.file_stem()?.to_str()?.to_string();
            let reason = stem
                .split_once('_')
                .map(|(_, r)| r.replace('-', " "))
                .unwrap_or_default();
            Some(SafetyBackup {
                created: meta.modified().ok()?.into(),
                bytes: meta.len(),
                reason,
                path,
            })
        })
        .collect();
    out.sort_by_cached_key(|backup| std::cmp::Reverse(chronological_key(&backup.path)));
    out
}

/// Permanently deletes a single safety backup zip belonging to `game`.
pub fn delete_safety_backup(
    config: &AppConfig,
    game: &GameEntry,
    zip_path: &Path,
) -> Result<()> {
    if zip_path.extension().and_then(|x| x.to_str()) != Some("zip") {
        bail!("Not a safety backup zip: {}", zip_path.display());
    }
    if !zip_path.is_file() {
        bail!("Safety backup {} does not exist.", zip_path.display());
    }
    let expected_dir = game_safety_dir(config, game);
    let canon_dir = fs::canonicalize(&expected_dir).with_context(|| {
        format!(
            "Safety backup folder {} does not exist.",
            expected_dir.display()
        )
    })?;
    let parent = zip_path
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .with_context(|| {
            format!("Invalid safety backup path: {}", zip_path.display())
        })?;
    if parent != canon_dir {
        bail!(
            "Refusing to delete file outside {}'s safety backups folder.",
            game.name
        );
    }
    fs::remove_file(zip_path).with_context(|| {
        format!("Failed to delete safety backup {}", zip_path.display())
    })?;
    let _ = fs::remove_dir(&expected_dir);
    Ok(())
}

/// Permanently deletes every safety backup zip for `game` and returns how many were removed.
pub fn delete_all_safety_backups(
    config: &AppConfig,
    game: &GameEntry,
) -> Result<usize> {
    let dir = game_safety_dir(config, game);
    if !dir.exists() {
        return Ok(0);
    }
    let count = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("zip"))
        .count();
    fs::remove_dir_all(&dir).with_context(|| {
        format!("Failed to remove safety backups {}", dir.display())
    })?;
    Ok(count)
}

/// Reads the description embedded in a SaveVault zip, if present.
pub fn read_backup_info(zip_path: &Path) -> Option<BackupInfo> {
    let file = File::open(zip_path).ok()?;
    let mut archive = ZipArchive::new(BufReader::new(file)).ok()?;
    let mut entry = archive.by_name(BACKUP_INFO_FILE).ok()?;
    let mut raw = String::new();
    entry.read_to_string(&mut raw).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Unpacks the files of a SaveVault zip into `roots` (overwriting same-named files, leaving
/// others alone), bounded like any archive from elsewhere. Returns the number of files written.
///
/// This writes straight into the folders it is given. The saves of a tracked game are put back
/// with [`undo_from_safety_backup`], which keeps a safety backup of what it replaces.
pub fn restore_roots_zip(zip_path: &Path, roots: &[SaveRoot]) -> Result<usize> {
    restore_roots_zip_with_limits(zip_path, roots, ArchiveLimits::default())
}

/// [`restore_roots_zip`] enforcing explicit entry/size bounds.
pub fn restore_roots_zip_with_limits(
    zip_path: &Path,
    roots: &[SaveRoot],
    limits: ArchiveLimits,
) -> Result<usize> {
    let file = File::open(zip_path)
        .with_context(|| format!("Failed to open {}", zip_path.display()))?;
    let mut archive =
        ZipArchive::new(BufReader::new(file)).context("Not a valid zip archive")?;
    if archive.len() > limits.max_entries {
        return Err(SafetyError::EntryLimitExceeded {
            archive: zip_path.to_path_buf(),
            limit: limits.max_entries,
        }
        .into());
    }
    let mut count = 0usize;
    let mut total_written = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let entry_name = name.to_string_lossy().into_owned();
        let mut comps = name.components();
        let Some(Component::Normal(root_id)) = comps.next() else {
            continue;
        };
        let rel: PathBuf = comps.collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let Some(root) = roots
            .iter()
            .find(|r| root_id.to_str() == Some(r.id.as_str()))
        else {
            continue;
        };
        if root.path.as_os_str().is_empty() {
            continue;
        }
        let target = root.path.join(&rel);
        copy_entry_to_file_bounded(
            &mut entry,
            &target,
            &entry_name,
            &mut total_written,
            limits,
        )?;
        count += 1;
    }
    Ok(count)
}

/// Puts the files of a safety backup back into the game's folders: same-named files are
/// replaced, others are left alone. What is there now is zipped first, so this can be undone
/// in turn. Returns the number of files put back.
///
/// The chosen backup is read in full before the new one is made: with few backups kept, the
/// new one can push the chosen one out of the folder.
pub fn undo_from_safety_backup(
    config: &AppConfig,
    game: &GameEntry,
    zip: &Path,
    running: RunningGames<'_>,
) -> Result<usize> {
    let data_folder = safety_root(config)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&data_folder)?;
    let staged = tempfile::Builder::new()
        .prefix(".undo-")
        .tempdir_in(&data_folder)
        .with_context(|| {
            format!("Failed to create a folder in {}", data_folder.display())
        })?;
    extract_zip(zip, staged.path(), ArchiveTrust::of(config, zip))?;
    let contents = game
        .active_roots()
        .into_iter()
        .filter(|root| staged.path().join(&root.id).is_dir())
        .map(|root| {
            let folder = staged.path().join(&root.id);
            RootContent::from_loose_files(&root, &folder, Leftovers::Keep)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let report = LiveOverwrite::of(game)
        .because(OverwriteReason::Undo)
        .while_running(running)
        .put_in_place(config, &contents)?;
    Ok(report.files_in_place)
}

fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Extracts a zip into `dst`, refusing entries that would land outside it and bounding its
/// size like any archive that came from elsewhere.
pub fn extract_zip_safely(archive_path: &Path, dst: &Path) -> Result<usize> {
    extract_zip(archive_path, dst, ArchiveTrust::Untrusted)
}

/// Extracts a zip into `dst`; entries that would land outside it are refused whatever the
/// trust, and only an archive of [`ArchiveTrust::Untrusted`] origin is bounded in size.
pub fn extract_zip(
    archive_path: &Path,
    dst: &Path,
    trust: ArchiveTrust,
) -> Result<usize> {
    extract_zip_with_limits(archive_path, dst, trust.limits())
}

/// [`extract_zip_safely`] enforcing explicit entry and byte bounds.
pub fn extract_zip_with_limits(
    archive_path: &Path,
    dst: &Path,
    limits: ArchiveLimits,
) -> Result<usize> {
    let file = File::open(archive_path)
        .with_context(|| format!("Failed to open {}", archive_path.display()))?;
    let mut archive = ZipArchive::new(BufReader::new(file)).with_context(|| {
        format!("{} is not a valid zip archive", archive_path.display())
    })?;
    if archive.len() > limits.max_entries {
        return Err(SafetyError::EntryLimitExceeded {
            archive: archive_path.to_path_buf(),
            limit: limits.max_entries,
        }
        .into());
    }
    fs::create_dir_all(dst)?;
    let mut count = 0usize;
    let mut total_written = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name().and_then(|p| safe_relative(&p)) else {
            continue;
        };
        let entry_name = rel.to_string_lossy().into_owned();
        let target = dst.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if !entry.is_file() {
            continue; // symlinks and other special entries are not save data
        }
        copy_entry_to_file_bounded(
            &mut entry,
            &target,
            &entry_name,
            &mut total_written,
            limits,
        )?;
        count += 1;
    }
    Ok(count)
}

/// Extracts a `.tar`, `.tar.gz` or `.tgz` into `dst`, refusing entries that would land
/// outside it and skipping links / devices.
pub fn extract_tar_safely(archive_path: &Path, dst: &Path) -> Result<usize> {
    extract_tar_with_limits(archive_path, dst, ArchiveLimits::default())
}

/// [`extract_tar_safely`] enforcing explicit entry and byte bounds.
pub fn extract_tar_with_limits(
    archive_path: &Path,
    dst: &Path,
    limits: ArchiveLimits,
) -> Result<usize> {
    let file = File::open(archive_path)
        .with_context(|| format!("Failed to open {}", archive_path.display()))?;
    let lower = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let reader: Box<dyn Read> = if lower.ends_with(".gz") || lower.ends_with(".tgz") {
        Box::new(GzDecoder::new(BufReader::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };
    fs::create_dir_all(dst)?;
    let mut archive = tar::Archive::new(reader);
    let mut count = 0usize;
    let mut entries_seen = 0usize;
    let mut total_written = 0u64;
    for entry in archive.entries().with_context(|| {
        format!("{} is not a valid tar archive", archive_path.display())
    })? {
        entries_seen += 1;
        if entries_seen > limits.max_entries {
            return Err(SafetyError::EntryLimitExceeded {
                archive: archive_path.to_path_buf(),
                limit: limits.max_entries,
            }
            .into());
        }
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let Some(rel) = safe_relative(&entry.path()?) else {
            continue;
        };
        let entry_name = rel.to_string_lossy().into_owned();
        let target = dst.join(&rel);
        if kind.is_dir() {
            fs::create_dir_all(&target)?;
        } else if kind.is_file() {
            copy_entry_to_file_bounded(
                &mut entry,
                &target,
                &entry_name,
                &mut total_written,
                limits,
            )?;
            count += 1;
        }
    }
    Ok(count)
}

/// Extracts any supported archive (`.zip`, `.tar`, `.tar.gz`, `.tgz`).
pub fn extract_archive(archive_path: &Path, dst: &Path) -> Result<usize> {
    let lower = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    if lower.ends_with(".zip") {
        extract_zip_safely(archive_path, dst)
    } else if lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar")
    {
        extract_tar_safely(archive_path, dst)
    } else {
        bail!("Unsupported archive type: {}", archive_path.display());
    }
}

/// True for file names `extract_archive` understands.
pub fn is_supported_archive(path: &Path) -> bool {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn zip_extraction_never_escapes_destination() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("evil.zip");
        {
            let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
            zip.start_file("../outside.txt", zip_options()).unwrap();
            zip.write_all(b"nope").unwrap();
            zip.start_file("/abs.txt", zip_options()).unwrap();
            zip.write_all(b"nope").unwrap();
            zip.start_file("saves/slot1.sav", zip_options()).unwrap();
            zip.write_all(b"ok").unwrap();
            zip.finish().unwrap();
        }
        let dst = tmp.path().join("out/inner");
        let n = extract_zip_safely(&zip_path, &dst).unwrap();
        assert_eq!(fs::read(dst.join("saves/slot1.sav")).unwrap(), b"ok");
        assert!(!tmp.path().join("out/outside.txt").exists());
        assert!(!tmp.path().join("outside.txt").exists());
        // Only entries that stay inside the destination are written.
        let written: Vec<_> = walkdir::WalkDir::new(&dst)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .collect();
        assert_eq!(written.len(), n);
        assert!(written.iter().all(|e| e.path().starts_with(&dst)));
    }

    #[cfg(unix)]
    fn backup_info() -> BackupInfo {
        BackupInfo {
            game_id: GameId::new("steam:test"),
            game_name: "Test".to_string(),
            profile: String::new(),
            created_at: Utc::now(),
            reason: "test".to_string(),
            machine: String::new(),
            roots: Vec::new(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_is_refused_when_part_of_the_folder_cannot_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(saves.join("chars")).unwrap();
        fs::write(saves.join("slot1.sav"), b"1").unwrap();
        fs::write(saves.join("chars/hero.sav"), b"hero").unwrap();
        fs::write(saves.join("locked.sav"), b"locked").unwrap();
        let root = SaveRoot {
            path: saves.clone(),
            enabled: true,
            ..Default::default()
        };
        let zip = tmp.path().join("out/backup.zip");
        let lock = |path: &Path, mode: u32| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap()
        };
        lock(&saves.join("chars"), 0o000);
        lock(&saves.join("locked.sav"), 0o000);
        if fs::read(saves.join("locked.sav")).is_ok() {
            return; // running as root
        }

        let folder_result = write_roots_zip(
            &zip,
            std::slice::from_ref(&root),
            &["locked.sav".to_string()],
            &[],
            &backup_info(),
        );
        let file_result = write_roots_zip(
            &zip,
            std::slice::from_ref(&root),
            &["chars".to_string()],
            &[],
            &backup_info(),
        );
        lock(&saves.join("chars"), 0o755);
        lock(&saves.join("locked.sav"), 0o644);

        let folder_error = folder_result.unwrap_err().to_string();
        assert!(folder_error.contains("chars"), "{folder_error}");
        let file_error = file_result.unwrap_err().to_string();
        assert!(file_error.contains("locked.sav"), "{file_error}");
        assert!(!zip.exists(), "no zip that lacks files is left behind");
    }

    #[test]
    fn tar_gz_extraction_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("a")).unwrap();
        fs::write(src.join("a/one.sav"), b"1").unwrap();
        let tgz = tmp.path().join("s.tar.gz");
        {
            let enc = flate2::write::GzEncoder::new(
                File::create(&tgz).unwrap(),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(enc);
            builder.append_dir_all("pack", &src).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let dst = tmp.path().join("dst");
        assert_eq!(extract_archive(&tgz, &dst).unwrap(), 1);
        assert_eq!(fs::read(dst.join("pack/a/one.sav")).unwrap(), b"1");
        assert!(is_supported_archive(&tgz));
        assert!(!is_supported_archive(Path::new("save.rar")));
    }

    #[test]
    fn safety_backup_deletion_removes_only_zips_inside_games_safety_dir() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.path().join("repo");
        let save_dir = tmp.path().join("saves");
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(save_dir.join("slot.sav"), b"data").unwrap();
        let game = GameEntry {
            id: GameId::new("steam:safety_test"),
            name: "Safety Test".into(),
            game_slug: "safety_test".into(),
            provider: crate::models::Provider::Steam,
            save_dir,
            ..Default::default()
        };

        let z1 = create_safety_backup(&cfg, &game, "first").unwrap().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let z2 = create_safety_backup(&cfg, &game, "second")
            .unwrap()
            .unwrap();
        assert_eq!(list_safety_backups(&cfg, &game).len(), 2);

        // Outside zip is rejected even if it exists.
        let outside = tmp.path().join("outside.zip");
        fs::write(&outside, b"keep me").unwrap();
        assert!(delete_safety_backup(&cfg, &game, &outside).is_err());
        assert!(outside.is_file());

        // Single delete removes z1 only.
        delete_safety_backup(&cfg, &game, &z1).unwrap();
        assert!(!z1.exists());
        assert!(z2.is_file());

        // Delete all removes z2 and the now-empty game safety dir.
        assert_eq!(delete_all_safety_backups(&cfg, &game).unwrap(), 1);
        assert!(!z2.exists());
        assert!(list_safety_backups(&cfg, &game).is_empty());
    }

    #[test]
    fn write_roots_zip_cleans_up_temp_file_on_write_failure() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot.sav"), b"data").unwrap();
        let root = SaveRoot {
            id: "main".into(),
            path: saves,
            enabled: true,
            ..Default::default()
        };
        let blocked_dst = tmp.path().join("blocked.zip");
        fs::create_dir_all(&blocked_dst).unwrap();
        let info = BackupInfo {
            game_id: GameId::new("steam:test"),
            game_name: "Test".into(),
            profile: String::new(),
            created_at: Utc::now(),
            reason: "test".into(),
            machine: "pc".into(),
            roots: Vec::new(),
        };
        assert!(write_roots_zip(&blocked_dst, &[root], &[], &[], &info).is_err());
        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("part") || name.contains("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn extract_zip_with_limits_rejects_archives_exceeding_total_bytes_or_entry_count() {
        let tmp = TempDir::new().unwrap();
        let zip_path = tmp.path().join("big.zip");
        {
            let mut zip = ZipWriter::new(File::create(&zip_path).unwrap());
            zip.start_file("a.sav", zip_options()).unwrap();
            zip.write_all(&vec![b'A'; 1024]).unwrap();
            zip.start_file("b.sav", zip_options()).unwrap();
            zip.write_all(&vec![b'B'; 1024]).unwrap();
            zip.finish().unwrap();
        }
        let err_total = extract_zip_with_limits(
            &zip_path,
            &tmp.path().join("out1"),
            ArchiveLimits {
                max_entries: 10,
                max_file_bytes: 2048,
                max_total_bytes: 1500,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            err_total.contains("total extracted byte limit"),
            "{err_total}"
        );
        assert!(!tmp.path().join("out1/b.sav").exists());

        let err_entries = extract_zip_with_limits(
            &zip_path,
            &tmp.path().join("out2"),
            ArchiveLimits {
                max_entries: 1,
                max_file_bytes: 4096,
                max_total_bytes: 8192,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err_entries.contains("entry limit"), "{err_entries}");
    }

    #[test]
    fn extract_tar_with_limits_rejects_archives_exceeding_max_file_bytes() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("huge.sav"), vec![b'Z'; 4096]).unwrap();
        let tgz = tmp.path().join("bomb.tar.gz");
        {
            let enc = flate2::write::GzEncoder::new(
                File::create(&tgz).unwrap(),
                flate2::Compression::best(),
            );
            let mut builder = tar::Builder::new(enc);
            builder.append_dir_all("pack", &src).unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        let dst = tmp.path().join("out");
        let err = extract_tar_with_limits(
            &tgz,
            &dst,
            ArchiveLimits {
                max_entries: 10,
                max_file_bytes: 512,
                max_total_bytes: 4096,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("single-file limit"), "{err}");
        assert!(!dst.join("pack/huge.sav").exists());
    }
}
