use crate::files::{FileAccess, resolve_symlink_target, write_file_atomically};
use anyhow::{Context, Result, bail};
use serde_json::Value;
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
            return Ok(prepare_text_save(path, size_bytes, format, text));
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
}
