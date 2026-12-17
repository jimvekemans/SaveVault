use crate::files::{FileAccess, resolve_symlink_target, write_file_atomically};
use crate::models::{AppConfig, GameEntry};
use crate::overwrite::{
    Leftovers, LiveOverwrite, OverwriteError, OverwriteReason, RootContent,
    RunningGames, StoredFile, StoredSource,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_EDITABLE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_BINARY_PREVIEW_BYTES: usize = 64 * 1024;
const MAX_EXTRACTED_STRINGS: usize = 2000;

/// Detected save file encoding/format for viewing and editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFileFormat {
    Json,
    StructuredText,
    PlainText,
    Binary,
}

impl SaveFileFormat {
    /// Human-readable label shown in the Save Editor header badge.
    pub fn display_name(&self) -> &'static str {
        match self {
            SaveFileFormat::Json => "JSON (Editable)",
            SaveFileFormat::StructuredText => "Config / Structured Text (Editable)",
            SaveFileFormat::PlainText => "Plain Text (Editable)",
            SaveFileFormat::Binary => "Binary Save (Read-Only Hex & Strings)",
        }
    }

    /// Whether direct text editing is supported for this format.
    pub fn is_editable(&self) -> bool {
        !matches!(self, SaveFileFormat::Binary)
    }
}

/// Loaded save file ready for text editing or binary inspection.
#[derive(Debug, Clone)]
pub struct LoadedSaveFile {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub format: SaveFileFormat,
    pub editable: bool,
    pub text_content: String,
    pub hex_preview: String,
    pub extracted_strings: Vec<String>,
    /// SHA-256 of the bytes that were read, for an editable file: a save is refused when the
    /// file on disk is no longer this.
    pub disk_hash: Option<String>,
}

fn is_structured_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "ini"
            | "cfg"
            | "conf"
            | "xml"
            | "toml"
            | "yaml"
            | "yml"
            | "vdf"
            | "acf"
            | "plist"
            | "csv"
            | "properties"
    )
}

fn format_hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (row_idx, chunk) in bytes.chunks(16).enumerate() {
        let offset = row_idx * 16;
        let _ = write!(out, "{offset:08x}:  ");
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if let Some(b) = chunk.get(i) {
                let _ = write!(out, "{b:02x} ");
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for &b in chunk {
            let ch = if (0x20..=0x7e).contains(&b) {
                b as char
            } else {
                '.'
            };
            out.push(ch);
        }
        out.push_str("|\n");
    }
    out
}

fn extract_printable_strings(bytes: &[u8], min_len: usize) -> Vec<String> {
    let mut strings = Vec::new();
    let mut current = String::new();
    for &b in bytes {
        if (0x20..=0x7e).contains(&b) {
            current.push(b as char);
        } else {
            if current.len() >= min_len {
                strings.push(std::mem::take(&mut current));
                if strings.len() >= MAX_EXTRACTED_STRINGS {
                    return strings;
                }
            } else {
                current.clear();
            }
        }
    }
    if current.len() >= min_len && strings.len() < MAX_EXTRACTED_STRINGS {
        strings.push(current);
    }
    strings
}

/// Inspects a save file on disk, detecting whether it is editable JSON/text or read-only binary.
pub fn inspect_save_file(path: &Path) -> Result<LoadedSaveFile> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Cannot access save file {}", path.display()))?;
    let size_bytes = meta.len();

    let ext = standardize_extension(path);

    let file = File::open(path)
        .with_context(|| format!("Failed to open save file {}", path.display()))?;

    if size_bytes <= MAX_EDITABLE_BYTES {
        let buf = gather_editable_bytes(file, size_bytes, path)?;

        if !buf.contains(&0)
            && let Ok(text) = String::from_utf8(buf.clone())
        {
            let format = detect_text_format(&text, &ext);
            let mut loaded = prepare_text_save(path, size_bytes, format, text);
            loaded.disk_hash = Some(hash_of(&buf));
            return Ok(loaded);
        }

        let preview_slice = &buf[..buf.len().min(MAX_BINARY_PREVIEW_BYTES)];
        return Ok(prepare_binary_save(path, size_bytes, preview_slice));
    }

    let preview_buf = gather_binary_preview(file, path)?;
    Ok(prepare_binary_save(path, size_bytes, &preview_buf))
}

fn standardize_extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default()
}

fn gather_editable_bytes(file: File, size_bytes: u64, path: &Path) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(size_bytes as usize);
    file.take(MAX_EDITABLE_BYTES + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(buf)
}

fn gather_binary_preview(file: File, path: &Path) -> Result<Vec<u8>> {
    let mut preview_buf = Vec::with_capacity(MAX_BINARY_PREVIEW_BYTES);
    file.take(MAX_BINARY_PREVIEW_BYTES as u64)
        .read_to_end(&mut preview_buf)
        .with_context(|| format!("Failed to preview {}", path.display()))?;
    Ok(preview_buf)
}

fn detect_text_format(text: &str, ext: &str) -> SaveFileFormat {
    let trimmed = text.trim();
    let looks_json = ext == "json"
        || ((trimmed.starts_with('{') || trimmed.starts_with('['))
            && serde_json::from_str::<Value>(trimmed).is_ok());

    if looks_json {
        SaveFileFormat::Json
    } else if is_structured_text_ext(ext) {
        SaveFileFormat::StructuredText
    } else {
        SaveFileFormat::PlainText
    }
}

fn prepare_text_save(
    path: &Path,
    size_bytes: u64,
    format: SaveFileFormat,
    text: String,
) -> LoadedSaveFile {
    LoadedSaveFile {
        path: path.to_path_buf(),
        size_bytes,
        format,
        editable: true,
        text_content: text,
        hex_preview: String::new(),
        extracted_strings: Vec::new(),
        disk_hash: None,
    }
}

fn prepare_binary_save(path: &Path, size_bytes: u64, preview: &[u8]) -> LoadedSaveFile {
    LoadedSaveFile {
        path: path.to_path_buf(),
        size_bytes,
        format: SaveFileFormat::Binary,
        editable: false,
        text_content: String::new(),
        hex_preview: format_hex_dump(preview),
        extracted_strings: extract_printable_strings(preview, 4),
        disk_hash: None,
    }
}

/// Pretty-prints raw JSON content using `serde_json`.
pub fn format_json_content(raw: &str) -> Result<String> {
    let parsed: Value = serde_json::from_str(raw).context("Invalid JSON syntax")?;
    serde_json::to_string_pretty(&parsed).context("Failed to format JSON")
}

/// Validates edited content according to the save file's format.
pub fn validate_save_content(format: SaveFileFormat, content: &str) -> Result<()> {
    match format {
        SaveFileFormat::Binary => {
            bail!(
                "Binary save files are read-only and cannot be saved via the text editor."
            );
        }
        SaveFileFormat::Json => {
            serde_json::from_str::<Value>(content).context("Invalid JSON syntax")?;
            Ok(())
        }
        SaveFileFormat::StructuredText | SaveFileFormat::PlainText => Ok(()),
    }
}

/// Whether the previous file is kept as `<name>.sgm.bak` before an edit is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditBackup {
    Create,
    Skip,
}

/// Validates and writes edited text save content back to `path`.
pub fn save_edited_file(
    path: &Path,
    format: SaveFileFormat,
    content: &str,
    backup: EditBackup,
) -> Result<Option<PathBuf>> {
    validate_save_content(format, content)?;

    let backup_path = if backup == EditBackup::Create && path.exists() {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid save filename for backup")?;
        let bak = path.with_file_name(format!("{name}.sgm.bak"));
        fs::copy(path, &bak).with_context(|| {
            format!("Failed to create backup file {}", bak.display())
        })?;
        Some(bak)
    } else {
        None
    };

    let target = resolve_symlink_target(path);
    write_file_atomically(&target, content.as_bytes(), FileAccess::KeepExisting)
        .with_context(|| format!("Failed to write save file {}", target.display()))?;
    Ok(backup_path)
}

/// SHA-256 of `bytes`, in lower-case hex.
fn hash_of(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Why an edit was not written. Nothing was changed.
#[derive(Debug, thiserror::Error)]
pub enum EditRefused {
    #[error("{0}")]
    Invalid(String),
    #[error(
        "{} is not what was opened here: the game or another program changed it since. Nothing was written. Copy your text if you want to keep it, then use Reload from Disk.",
        .0.display()
    )]
    ChangedOnDisk(PathBuf),
    #[error("{} is gone from the disk since it was opened here. Nothing was written.", .0.display())]
    Gone(PathBuf),
    #[error("{0}")]
    NotEditable(String),
    #[error(transparent)]
    Overwrite(#[from] OverwriteError),
    #[error("Could not write {}: {reason}", .path.display())]
    Write { path: PathBuf, reason: String },
}

/// An edit to write back.
pub struct EditRequest<'a> {
    pub path: &'a Path,
    pub format: SaveFileFormat,
    pub content: &'a str,
    /// [`LoadedSaveFile::disk_hash`] of the file the player edited.
    pub opened_as: &'a str,
    pub backup: EditBackup,
}

/// What a written edit left behind.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EditDone {
    /// The `.sgm.bak` copy beside the file, when one was asked for.
    pub backup: Option<PathBuf>,
    /// The safety zip of the game's saves taken before the file was replaced.
    pub safety_zip: Option<PathBuf>,
}

/// Writes an edit back to the file it came from, and only if the file is still what was
/// opened. A file in the saves of a tracked game goes through [`LiveOverwrite`]: not while
/// the game runs, with a safety zip and a note for recovery. Any other file is written
/// atomically.
pub fn write_edit(
    config: &AppConfig,
    request: &EditRequest<'_>,
    running: RunningGames<'_>,
) -> Result<EditDone, EditRefused> {
    validate_save_content(request.format, request.content)
        .map_err(|err| EditRefused::Invalid(format!("{err:#}")))?;
    let target = resolve_symlink_target(request.path);
    let now = match fs::read(&target) {
        Ok(bytes) => hash_of(&bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(EditRefused::Gone(request.path.to_path_buf()));
        }
        Err(err) => {
            return Err(EditRefused::Write {
                path: target,
                reason: err.to_string(),
            });
        }
    };
    if now != request.opened_as {
        return Err(EditRefused::ChangedOnDisk(request.path.to_path_buf()));
    }
    let backup = write_backup_if_asked(request, &target)?;
    let safety_zip = match owner_of(config, &target) {
        Some(owner) => Some(write_through_overwrite(config, owner, request, running)?),
        None => {
            write_file_atomically(
                &target,
                request.content.as_bytes(),
                FileAccess::KeepExisting,
            )
            .map_err(|err| EditRefused::Write {
                path: target.clone(),
                reason: format!("{err:#}"),
            })?;
            None
        }
    };
    Ok(EditDone {
        backup,
        safety_zip: safety_zip.flatten(),
    })
}

fn write_backup_if_asked(
    request: &EditRequest<'_>,
    target: &Path,
) -> Result<Option<PathBuf>, EditRefused> {
    if request.backup != EditBackup::Create {
        return Ok(None);
    }
    let name = target.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        EditRefused::NotEditable("The file name cannot be used for a backup.".into())
    })?;
    let backup = target.with_file_name(format!("{name}.sgm.bak"));
    fs::copy(target, &backup).map_err(|err| EditRefused::Write {
        path: backup.clone(),
        reason: err.to_string(),
    })?;
    Ok(Some(backup))
}

/// The tracked game whose save folder holds `file`, and the folder.
struct Owner {
    game: GameEntry,
    root: crate::models::SaveRoot,
    rel: PathBuf,
}

fn owner_of(config: &AppConfig, file: &Path) -> Option<Owner> {
    let file = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    config
        .games
        .iter()
        .filter(|game| !game.is_placeholder())
        .find_map(|game| {
            game.active_roots().into_iter().find_map(|root| {
                let folder = fs::canonicalize(&root.path).unwrap_or(root.path.clone());
                let rel = file.strip_prefix(&folder).ok()?.to_path_buf();
                Some(Owner {
                    game: game.clone(),
                    root,
                    rel,
                })
            })
        })
}

fn write_through_overwrite(
    config: &AppConfig,
    owner: Owner,
    request: &EditRequest<'_>,
    running: RunningGames<'_>,
) -> Result<Option<PathBuf>, EditRefused> {
    let content = RootContent {
        root: owner.root,
        files: vec![StoredFile {
            rel: owner.rel,
            source: StoredSource::Bytes(request.content.as_bytes().to_vec()),
        }],
        leftovers: Leftovers::Keep,
    };
    let report = LiveOverwrite::of(&owner.game)
        .because(OverwriteReason::SaveEditor)
        .while_running(running)
        .put_in_place(config, &[content])?;
    Ok(report.safety_zip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn formats_json_and_validates_edited_content() {
        let pretty = format_json_content(r#"{"hp":100,"name":"hero"}"#).unwrap();
        assert!(pretty.contains('\n'));
        assert!(format_json_content("{broken").is_err());
        assert!(validate_save_content(SaveFileFormat::Binary, "x").is_err());
        assert!(validate_save_content(SaveFileFormat::Json, "{broken").is_err());
        assert!(validate_save_content(SaveFileFormat::Json, &pretty).is_ok());
    }

    #[test]
    fn detects_binary_on_nul_and_large_files() {
        let tmp = TempDir::new().unwrap();
        let bin = tmp.path().join("data.sav");
        fs::write(&bin, b"SAVE\0\x01\x02ABCD").unwrap();
        let loaded = inspect_save_file(&bin).unwrap();
        assert_eq!(loaded.format, SaveFileFormat::Binary);
        assert!(!loaded.editable);
        assert!(loaded.extracted_strings.iter().any(|s| s == "SAVE"));
    }

    #[test]
    fn save_edited_file_writes_atomically_and_creates_bak_when_requested() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("settings.json");
        fs::write(&file, r#"{"vol":5}"#).unwrap();

        let bak = save_edited_file(
            &file,
            SaveFileFormat::Json,
            r#"{"vol":9}"#,
            EditBackup::Create,
        )
        .unwrap()
        .unwrap();
        assert_eq!(fs::read_to_string(&bak).unwrap(), r#"{"vol":5}"#);
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"vol":9}"#);

        // Invalid JSON fails before overwriting live file.
        assert!(
            save_edited_file(&file, SaveFileFormat::Json, "{bad", EditBackup::Skip)
                .is_err()
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"vol":9}"#);

        // Symlinked save writes through to target without detaching the link.
        #[cfg(unix)]
        {
            let real = tmp.path().join("real.txt");
            let link = tmp.path().join("link.txt");
            fs::write(&real, "old").unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            save_edited_file(&link, SaveFileFormat::PlainText, "new", EditBackup::Skip)
                .unwrap();
            assert!(link.is_symlink());
            assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        }
    }

    // ---- Writing an edit back ---------------------------------------------------------

    use crate::models::{GameId, Provider};
    use std::collections::BTreeSet;

    fn config_in(tmp: &Path) -> AppConfig {
        let mut config = crate::config::default_config();
        config.local_repo_path = tmp.join("data/repo");
        config
    }

    fn tracked_game(saves: &Path) -> GameEntry {
        GameEntry {
            id: GameId::new("steam:g"),
            name: "G".to_string(),
            game_slug: "g".to_string(),
            provider: Provider::Steam,
            save_dir: saves.to_path_buf(),
            enabled: true,
            ..Default::default()
        }
    }

    fn open(path: &Path) -> LoadedSaveFile {
        inspect_save_file(path).unwrap()
    }

    fn request<'a>(
        loaded: &'a LoadedSaveFile,
        content: &'a str,
        backup: EditBackup,
    ) -> EditRequest<'a> {
        EditRequest {
            path: &loaded.path,
            format: loaded.format,
            content,
            opened_as: loaded.disk_hash.as_deref().unwrap(),
            backup,
        }
    }

    fn nobody_running() -> BTreeSet<GameId> {
        BTreeSet::new()
    }

    #[test]
    fn a_file_the_game_changed_since_it_was_opened_is_not_overwritten() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let file = tmp.path().join("slot.json");
        fs::write(&file, r#"{"hp":1}"#).unwrap();
        let loaded = open(&file);
        fs::write(&file, r#"{"hp":50,"level":9}"#).unwrap();
        let running = nobody_running();

        let refused = write_edit(
            &config,
            &request(&loaded, r#"{"hp":2}"#, EditBackup::Skip),
            RunningGames::Known(&running),
        );

        assert!(
            matches!(refused, Err(EditRefused::ChangedOnDisk(_))),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"hp":50,"level":9}"#);
    }

    #[test]
    fn a_file_that_is_gone_is_not_written_back_either() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let file = tmp.path().join("slot.json");
        fs::write(&file, "{}").unwrap();
        let loaded = open(&file);
        fs::remove_file(&file).unwrap();
        let running = nobody_running();

        let refused = write_edit(
            &config,
            &request(&loaded, "{}", EditBackup::Skip),
            RunningGames::Known(&running),
        );

        assert!(matches!(refused, Err(EditRefused::Gone(_))), "{refused:?}");
        assert!(!file.exists());
    }

    #[test]
    fn a_file_outside_every_tracked_game_is_written_with_the_backup_beside_it() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let file = tmp.path().join("settings.json");
        fs::write(&file, r#"{"vol":5}"#).unwrap();
        let loaded = open(&file);
        let running = nobody_running();

        let done = write_edit(
            &config,
            &request(&loaded, r#"{"vol":9}"#, EditBackup::Create),
            RunningGames::Known(&running),
        )
        .unwrap();

        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"vol":9}"#);
        assert_eq!(
            fs::read_to_string(done.backup.unwrap()).unwrap(),
            r#"{"vol":5}"#
        );
        assert_eq!(done.safety_zip, None);
    }

    #[test]
    fn an_edit_that_is_not_valid_changes_nothing() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let file = tmp.path().join("slot.json");
        fs::write(&file, r#"{"hp":1}"#).unwrap();
        let loaded = open(&file);
        let running = nobody_running();

        let refused = write_edit(
            &config,
            &request(&loaded, "{broken", EditBackup::Create),
            RunningGames::Known(&running),
        );

        assert!(matches!(refused, Err(EditRefused::Invalid(_))));
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"hp":1}"#);
        assert!(!tmp.path().join("slot.json.sgm.bak").exists());
    }

    #[test]
    fn a_save_of_a_tracked_game_is_zipped_first_and_then_replaced() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(saves.join("slots")).unwrap();
        let file = saves.join("slots/one.json");
        fs::write(&file, r#"{"hp":1}"#).unwrap();
        let mut config = config_in(tmp.path());
        config.games.push(tracked_game(&saves));
        let loaded = open(&file);
        let running = nobody_running();

        let done = write_edit(
            &config,
            &request(&loaded, r#"{"hp":2}"#, EditBackup::Skip),
            RunningGames::Known(&running),
        )
        .unwrap();

        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"hp":2}"#);
        let zip = done.safety_zip.expect("the old save is in a safety zip");
        assert!(zip.exists());
        let archive = zip::ZipArchive::new(fs::File::open(&zip).unwrap()).unwrap();
        let names: Vec<String> = archive
            .file_names()
            .filter_map(Result::ok)
            .map(|name| name.into_owned())
            .collect();
        assert!(
            names.iter().any(|name| name.ends_with("slots/one.json")),
            "{names:?}"
        );
    }

    #[test]
    fn a_save_of_a_running_game_is_not_touched() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        let file = saves.join("one.json");
        fs::write(&file, r#"{"hp":1}"#).unwrap();
        let mut config = config_in(tmp.path());
        config.games.push(tracked_game(&saves));
        let loaded = open(&file);
        let running: BTreeSet<GameId> = [GameId::new("steam:g")].into();

        let refused = write_edit(
            &config,
            &request(&loaded, r#"{"hp":2}"#, EditBackup::Skip),
            RunningGames::Known(&running),
        );

        assert!(
            matches!(
                refused,
                Err(EditRefused::Overwrite(OverwriteError::Refused(
                    crate::overwrite::OverwriteRefused::GameRunning { .. }
                )))
            ),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"hp":1}"#);
    }
}
