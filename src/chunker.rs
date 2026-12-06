use crate::files::validate_file_name;
use crate::models::{LargeFileWarning, Provider, SyncSelectionMode};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const DEFAULT_CHUNK_SIZE_BYTES: u64 = 45 * 1024 * 1024;
pub const GITHUB_LFS_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const STREAM_BUF_SIZE: usize = 64 * 1024;

/// Metadata describing a large save file split into GitHub-safe chunks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkManifest {
    pub original_file_name: String,
    pub total_size: u64,
    pub full_sha256: String,
    pub chunk_size: u64,
    pub chunks: Vec<ChunkPartInfo>,
}

/// Metadata for a single chunk part file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkPartInfo {
    pub part_file_name: String,
    pub index: usize,
    pub size: u64,
    pub sha256: String,
}

/// A name a chunk manifest gives must be a plain file name in the folder it sits in.
pub fn validate_manifest_file_name(name: &str) -> Result<()> {
    validate_file_name(name).context("Invalid file name in a chunk manifest")
}

/// Returns the manifest filename for a split file.
pub fn manifest_file_name(file_name: &str) -> String {
    format!("{file_name}.sgm_manifest.json")
}

/// Returns true if a filename is a Save Game Manager chunk manifest.
pub fn is_manifest_file_name(name: &str) -> bool {
    name.ends_with(".sgm_manifest.json")
}

/// Returns true if a filename is a Save Game Manager chunk part.
pub fn is_chunk_part_file_name(name: &str) -> bool {
    name.contains(".sgm_part.")
}

/// Formats a byte slice as lowercase hexadecimal.
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes the SHA-256 hex digest of a file on disk using streaming I/O.
pub fn sha256_file(path: &Path) -> Result<String> {
    let file = File::open(path)
        .with_context(|| format!("Failed to open {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_SIZE];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(to_hex(&hasher.finalize()))
}

fn cleanup_split_artifacts(dst_dir: &Path, file_name: &str) -> Result<()> {
    let manifest_path = dst_dir.join(manifest_file_name(file_name));
    if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }
    let prefix = format!("{file_name}.sgm_part.");
    if let Ok(entries) = fs::read_dir(dst_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with(&prefix) && entry.path().is_file() {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

/// What happens to a save file larger than the policy's threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Oversized {
    /// Split into `.sgm_part.NNN` chunks plus a `.sgm_manifest.json`.
    Split,
    /// Copy it whole and report a warning.
    CopyWithWarning,
}

/// Size rules for copying one save file into the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LargeFilePolicy {
    pub threshold_bytes: u64,
    /// `0` means [`DEFAULT_CHUNK_SIZE_BYTES`].
    pub chunk_size_bytes: u64,
    pub oversized: Oversized,
}

/// Copies `src_file` into `dst_dir` as `file_name`; a file above the threshold is split or
/// copied with a warning, as `policy` says.
pub fn copy_or_split_file(
    src_file: &Path,
    dst_dir: &Path,
    file_name: &str,
    policy: LargeFilePolicy,
) -> Result<Option<LargeFileWarning>> {
    fs::create_dir_all(dst_dir).with_context(|| {
        format!(
            "Failed to create destination directory {}",
            dst_dir.display()
        )
    })?;
    let total_size = fs::metadata(src_file)
        .with_context(|| {
            format!("Failed to stat source save file {}", src_file.display())
        })?
        .len();

    if total_size <= policy.threshold_bytes {
        cleanup_split_artifacts(dst_dir, file_name)?;
        fs::copy(src_file, dst_dir.join(file_name)).with_context(|| {
            format!(
                "Failed to copy {} to {}",
                src_file.display(),
                dst_dir.join(file_name).display()
            )
        })?;
        return Ok(None);
    }

    let size_mb = total_size as f64 / (1024.0 * 1024.0);
    let threshold_mb = policy.threshold_bytes as f64 / (1024.0 * 1024.0);
    let lfs_note = if total_size >= GITHUB_LFS_MAX_FILE_BYTES {
        " (exceeds GitHub LFS 2 GB single-file limit)"
    } else {
        ""
    };
    let (split_applied, message) = match policy.oversized {
        Oversized::Split => {
            let chunk_size = match policy.chunk_size_bytes {
                0 => DEFAULT_CHUNK_SIZE_BYTES,
                size => size,
            };
            let chunk_count = split_into_chunks(
                src_file, dst_dir, file_name, total_size, chunk_size,
            )?;
            let message = format!(
                "Save file '{file_name}' ({size_mb:.2} MB) exceeded the {threshold_mb:.2} MB GitHub/LFS warning threshold{lfs_note} and was split into {chunk_count} chunks."
            );
            (true, message)
        }
        Oversized::CopyWithWarning => {
            cleanup_split_artifacts(dst_dir, file_name)?;
            fs::copy(src_file, dst_dir.join(file_name)).with_context(|| {
                format!(
                    "Failed to copy large save file {} to {}",
                    src_file.display(),
                    dst_dir.display()
                )
            })?;
            let message = format!(
                "Warning: Save file '{file_name}' ({size_mb:.2} MB) exceeds the {threshold_mb:.2} MB GitHub/LFS warning threshold{lfs_note} and auto-splitting is disabled."
            );
            (false, message)
        }
    };
    Ok(Some(LargeFileWarning {
        game_name: String::new(),
        provider: Provider::Steam,
        file_path: src_file.to_path_buf(),
        relative_path: file_name.to_string(),
        size_bytes: total_size,
        threshold_bytes: policy.threshold_bytes,
        split_applied,
        message,
    }))
}

/// Replaces any whole copy and old chunks of `file_name` in `dst_dir` with fresh chunks and a
/// manifest. Returns the number of chunks.
fn split_into_chunks(
    src_file: &Path,
    dst_dir: &Path,
    file_name: &str,
    total_size: u64,
    chunk_size: u64,
) -> Result<usize> {
    let raw_dst = dst_dir.join(file_name);
    if raw_dst.exists() {
        fs::remove_file(&raw_dst)?;
    }
    cleanup_split_artifacts(dst_dir, file_name)?;

    let file = File::open(src_file).with_context(|| {
        format!("Failed to open {} for splitting", src_file.display())
    })?;
    let mut reader = BufReader::new(file);
    let mut full_hasher = Sha256::new();
    let mut chunks = Vec::new();
    loop {
        let index = chunks.len();
        let part_name = format!("{file_name}.sgm_part.{index:03}");
        let part_path = dst_dir.join(&part_name);
        let Some((size, sha256)) =
            write_next_chunk(&mut reader, &part_path, chunk_size, &mut full_hasher)?
        else {
            break;
        };
        chunks.push(ChunkPartInfo {
            part_file_name: part_name,
            index,
            size,
            sha256,
        });
    }

    let manifest = ChunkManifest {
        original_file_name: file_name.to_string(),
        total_size,
        full_sha256: to_hex(&full_hasher.finalize()),
        chunk_size,
        chunks,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    fs::write(dst_dir.join(manifest_file_name(file_name)), manifest_json)?;
    Ok(manifest.chunks.len())
}

/// Copies up to `chunk_size` bytes from `reader` into `part_path`. Returns the part's size and
/// hash, or `None` (and no file) once the input is used up.
fn write_next_chunk(
    reader: &mut impl Read,
    part_path: &Path,
    chunk_size: u64,
    full_hasher: &mut Sha256,
) -> Result<Option<(u64, String)>> {
    let mut part_writer =
        BufWriter::new(File::create(part_path).with_context(|| {
            format!("Failed to create chunk {}", part_path.display())
        })?);
    let mut part_hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_SIZE];
    let mut written: u64 = 0;
    while written < chunk_size {
        let to_read = ((chunk_size - written) as usize).min(buf.len());
        let n = reader.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        part_writer.write_all(&buf[..n])?;
        part_hasher.update(&buf[..n]);
        full_hasher.update(&buf[..n]);
        written += n as u64;
    }
    part_writer.flush()?;
    if written == 0 {
        drop(part_writer);
        let _ = fs::remove_file(part_path);
        return Ok(None);
    }
    Ok(Some((written, to_hex(&part_hasher.finalize()))))
}

/// Checks whether a normalized relative path matches the game's `SyncSelectionMode`.
pub fn path_matches_selection(rel_path: &Path, selection: &SyncSelectionMode) -> bool {
    match selection {
        SyncSelectionMode::EntireFolder => true,
        SyncSelectionMode::SelectedFiles(selected) => {
            crate::pattern::PatternSet::new(selected)
                .matches(&normalize_rel_path(rel_path))
        }
    }
}

/// Normalizes a relative path using forward slashes for cross-platform consistency.
pub fn normalize_rel_path(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Restores files from `repo_dir` into `target_save_dir`, reassembling any `.sgm_manifest.json`
/// split saves with SHA-256 verification.
pub fn reassemble_or_copy_dir(
    repo_dir: &Path,
    target_save_dir: &Path,
    selection: &SyncSelectionMode,
) -> Result<usize> {
    if !repo_dir.exists() {
        bail!(
            "Repository save folder does not exist: {}",
            repo_dir.display()
        );
    }
    fs::create_dir_all(target_save_dir).with_context(|| {
        format!(
            "Failed to create target save directory {}",
            target_save_dir.display()
        )
    })?;

    let mut restored_count = 0usize;

    for entry in WalkDir::new(repo_dir)
        .into_iter()
        .filter_entry(|e| e.file_name().to_str() != Some(".git"))
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let rel = path.strip_prefix(repo_dir)?;
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

        if fname == ".gitattributes"
            || fname == ".gitkeep"
            || fname == "sgm_repo_metadata.json"
        {
            continue;
        }
        // SaveVault's own bookkeeping folders (other profiles, extra roots) are never save data.
        if rel
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|c| c.starts_with("@sgm_"))
        {
            continue;
        }

        if is_chunk_part_file_name(fname) {
            continue;
        }

        if is_manifest_file_name(fname) {
            let manifest_raw = fs::read_to_string(path).with_context(|| {
                format!("Failed to read manifest {}", path.display())
            })?;
            let manifest: ChunkManifest = serde_json::from_str(&manifest_raw)
                .with_context(|| {
                    format!("Failed to parse manifest {}", path.display())
                })?;
            validate_manifest_file_name(&manifest.original_file_name)?;

            let rel_parent = rel.parent().unwrap_or_else(|| Path::new(""));
            let original_rel = if rel_parent.as_os_str().is_empty() {
                PathBuf::from(&manifest.original_file_name)
            } else {
                rel_parent.join(&manifest.original_file_name)
            };

            if !path_matches_selection(&original_rel, selection) {
                continue;
            }

            let dst_file = target_save_dir.join(&original_rel);
            if let Some(parent) = dst_file.parent() {
                fs::create_dir_all(parent)?;
            }

            let src_dir = path.parent().unwrap_or(repo_dir);
            reassemble_from_manifest(&manifest, src_dir, &dst_file)?;
            restored_count += 1;
        } else {
            if !path_matches_selection(rel, selection) {
                continue;
            }
            let dst_file = target_save_dir.join(rel);
            if let Some(parent) = dst_file.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(path, &dst_file).with_context(|| {
                format!(
                    "Failed to copy {} to {}",
                    path.display(),
                    dst_file.display()
                )
            })?;
            restored_count += 1;
        }
    }

    Ok(restored_count)
}

/// Rebuilds one split file from its parts, verifying every chunk and the whole file.
pub fn reassemble_from_manifest(
    manifest: &ChunkManifest,
    parts_dir: &Path,
    dst_file: &Path,
) -> Result<()> {
    validate_manifest_file_name(&manifest.original_file_name)?;
    let mut parts = manifest.chunks.clone();
    parts.sort_by_key(|p| p.index);

    // Rebuild next to the destination and only swap it in once every hash matches, so a
    // damaged chunk can never leave a half-written or corrupt save where the game looks for it.
    // A save file that is a symbolic link is restored into its target; replacing the link
    // itself with a regular file would silently detach the two.
    let resolved;
    let dst_file = if dst_file.is_symlink() {
        resolved =
            fs::canonicalize(dst_file).unwrap_or_else(|_| dst_file.to_path_buf());
        resolved.as_path()
    } else {
        dst_file
    };
    let tmp_name = format!(
        ".{}.sgm_restore_tmp",
        dst_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("restored")
    );
    let tmp_file = dst_file.with_file_name(tmp_name);
    let result =
        reassemble_into(&parts, manifest, parts_dir, &tmp_file).and_then(|()| {
            fs::rename(&tmp_file, dst_file).with_context(|| {
                format!(
                    "Failed to move restored file into place: {}",
                    dst_file.display()
                )
            })
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp_file);
    }
    result
}

fn reassemble_into(
    parts: &[ChunkPartInfo],
    manifest: &ChunkManifest,
    parts_dir: &Path,
    out_path: &Path,
) -> Result<()> {
    let out = File::create(out_path).with_context(|| {
        format!("Failed to create restored file {}", out_path.display())
    })?;
    let mut writer = BufWriter::new(out);
    let mut full_hasher = Sha256::new();
    let mut total_written: u64 = 0;
    let mut buf = [0u8; STREAM_BUF_SIZE];

    for part in parts {
        validate_manifest_file_name(&part.part_file_name)?;
        let part_path = parts_dir.join(&part.part_file_name);
        let part_file = File::open(&part_path)
            .with_context(|| format!("Missing chunk part {}", part_path.display()))?;
        let mut reader = BufReader::new(part_file);
        let mut part_hasher = Sha256::new();
        let mut part_bytes: u64 = 0;

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            part_hasher.update(&buf[..n]);
            full_hasher.update(&buf[..n]);
            part_bytes += n as u64;
        }

        let actual_part_sha = to_hex(&part_hasher.finalize());
        if actual_part_sha != part.sha256 || part_bytes != part.size {
            bail!(
                "Chunk integrity mismatch for '{}' (expected sha256 {}, got {})",
                part.part_file_name,
                part.sha256,
                actual_part_sha
            );
        }
        total_written += part_bytes;
    }

    writer.flush()?;

    let actual_full_sha = to_hex(&full_hasher.finalize());
    if actual_full_sha != manifest.full_sha256 || total_written != manifest.total_size {
        bail!(
            "Reassembled file integrity mismatch for '{}' (expected sha256 {}, got {})",
            manifest.original_file_name,
            manifest.full_sha256,
            actual_full_sha
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_damaged_chunk_never_replaces_the_live_file() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("big.sav");
        let stored = tmp.path().join("repo");
        fs::create_dir_all(&stored).unwrap();
        let original: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &original).unwrap();
        // Threshold 1 KiB, chunks of 1 KiB: the file is split into five verified parts.
        copy_or_split_file(
            &src,
            &stored,
            "big.sav",
            LargeFilePolicy {
                threshold_bytes: 1024,
                chunk_size_bytes: 1024,
                oversized: Oversized::Split,
            },
        )
        .unwrap();
        let manifest: ChunkManifest = serde_json::from_str(
            &fs::read_to_string(stored.join(manifest_file_name("big.sav"))).unwrap(),
        )
        .unwrap();
        assert!(manifest.chunks.len() >= 4);

        // Healthy parts restore the exact file.
        let live = tmp.path().join("live/big.sav");
        fs::create_dir_all(live.parent().unwrap()).unwrap();
        fs::write(&live, b"current progress").unwrap();
        reassemble_from_manifest(&manifest, &stored, &live).unwrap();
        assert_eq!(fs::read(&live).unwrap(), original);

        // Damage one part: the restore fails and the file the game uses is left as it was.
        fs::write(&live, b"current progress").unwrap();
        let part = stored.join(&manifest.chunks[2].part_file_name);
        let mut bytes = fs::read(&part).unwrap();
        bytes[0] ^= 0xff;
        fs::write(&part, bytes).unwrap();
        assert!(reassemble_from_manifest(&manifest, &stored, &live).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"current progress");
        let leftovers: Vec<_> = fs::read_dir(live.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            leftovers.len(),
            1,
            "no temporary file is left behind: {leftovers:?}"
        );
    }

    #[test]
    fn manifest_path_traversal_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let save_dir = tmp.path().join("saves");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&save_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let part_bytes = b"payload";
        let sha = to_hex(&Sha256::digest(part_bytes));
        fs::write(repo.join("big.sav.sgm_part.000"), part_bytes).unwrap();
        fs::write(outside.join("secret.txt"), part_bytes).unwrap();

        for bad_name in [
            "../evil.sav",
            "/abs/path.sav",
            "sub/file.sav",
            r"sub\file.sav",
            "..",
            ".",
            "",
        ] {
            assert!(validate_manifest_file_name(bad_name).is_err(), "{bad_name}");

            let bad_orig = ChunkManifest {
                original_file_name: bad_name.to_string(),
                total_size: part_bytes.len() as u64,
                full_sha256: sha.clone(),
                chunk_size: 1024,
                chunks: vec![ChunkPartInfo {
                    part_file_name: "big.sav.sgm_part.000".to_string(),
                    index: 0,
                    size: part_bytes.len() as u64,
                    sha256: sha.clone(),
                }],
            };
            fs::write(
                repo.join("bad.sgm_manifest.json"),
                serde_json::to_string(&bad_orig).unwrap(),
            )
            .unwrap();
            assert!(
                reassemble_or_copy_dir(
                    &repo,
                    &save_dir,
                    &SyncSelectionMode::EntireFolder
                )
                .is_err(),
                "original_file_name '{bad_name}' must be rejected"
            );
            assert!(!tmp.path().join("evil.sav").exists());

            let bad_part = ChunkManifest {
                original_file_name: "safe.sav".to_string(),
                total_size: part_bytes.len() as u64,
                full_sha256: sha.clone(),
                chunk_size: 1024,
                chunks: vec![ChunkPartInfo {
                    part_file_name: if bad_name.is_empty() {
                        "".to_string()
                    } else if bad_name == "../evil.sav" {
                        "../outside/secret.txt".to_string()
                    } else {
                        bad_name.to_string()
                    },
                    index: 0,
                    size: part_bytes.len() as u64,
                    sha256: sha.clone(),
                }],
            };
            assert!(
                reassemble_from_manifest(&bad_part, &repo, &save_dir.join("safe.sav"))
                    .is_err(),
                "part_file_name for '{bad_name}' must be rejected"
            );
        }
    }
}
