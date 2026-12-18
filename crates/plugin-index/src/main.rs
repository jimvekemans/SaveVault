//! Maintainer tool for SaveVault's signed plugin index (`docs/PLUGINS.md`, section 7).
//!
//! ```text
//! plugin-index keygen <PUBLIC_KEY_FILE> <SECRET_KEY_FILE>
//! plugin-index add <INDEX> <MANIFEST> <FILES_DIR> <BASE_URL>
//! plugin-index sign <INDEX>          (secret key and password from the environment)
//! plugin-index verify <INDEX> <PUBLIC_KEY>
//! ```
//!
//! Exit codes: 0 done, 1 failed, 2 wrong usage.

use savevault_plugin_api::{
    Index, IndexedPlugin, MODULE_FILE, Manifest, Release, ReleaseFile,
};
use savevault_plugin_api::{compare_versions, is_valid_id};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
plugin-index: keep SaveVault's signed plugin index (docs/PLUGINS.md)

Usage:
  plugin-index keygen <PUBLIC_KEY_FILE> <SECRET_KEY_FILE>
      Make the signing key pair (Ed25519, minisign format). The secret key is encrypted with
      the password in PLUGIN_INDEX_SIGNING_PASSWORD (asked for if unset). Put the public key's
      second line into INDEX_PUBLIC_KEY in src/plugins/index.rs, and the secret key file into
      the GitHub secret PLUGIN_INDEX_SIGNING_KEY.
  plugin-index add <INDEX> <MANIFEST> <FILES_DIR> <BASE_URL>
      Add the release described by MANIFEST (plugins/<id>/plugin.json) to INDEX (created if
      missing), with the files in FILES_DIR: plugin.wasm and helpers named
      <program>-<os>-<arch>[.exe]. URLs are BASE_URL/<file>. Raises the sequence number.
  plugin-index sign <INDEX>
      Write <INDEX>.minisig with the secret key in PLUGIN_INDEX_SIGNING_KEY (its contents)
      and the password in PLUGIN_INDEX_SIGNING_PASSWORD.
  plugin-index verify <INDEX> <PUBLIC_KEY>
      Check <INDEX>.minisig against PUBLIC_KEY (the base64 line).

Exit codes: 0 done, 1 failed, 2 wrong usage.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match words.as_slice() {
        [] | ["--help" | "-h" | "help"] => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        ["keygen", public, secret] => keygen(Path::new(public), Path::new(secret)),
        ["add", index, manifest, dir, base] => {
            add(Path::new(index), Path::new(manifest), Path::new(dir), base)
        }
        ["sign", index] => sign(Path::new(index)),
        ["verify", index, key] => verify(Path::new(index), key),
        _ => {
            eprint!("{HELP}");
            return ExitCode::from(2);
        }
    };
    match outcome {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

type Outcome = Result<String, String>;

fn password() -> Option<String> {
    std::env::var("PLUGIN_INDEX_SIGNING_PASSWORD").ok()
}

fn keygen(public: &Path, secret: &Path) -> Outcome {
    if public.exists() || secret.exists() {
        return Err("a key file already exists there; move it away first".into());
    }
    let keys = minisign::KeyPair::generate_encrypted_keypair(
        minisign::KeyAlgorithm::Ed25519,
        password(),
    )
    .map_err(|e| e.to_string())?;
    let public_text = keys.pk.to_box().map_err(|e| e.to_string())?.into_string();
    let secret_text = keys
        .sk
        .to_box(None)
        .map_err(|e| e.to_string())?
        .into_string();
    write_new(secret, &secret_text)?;
    write_new(public, &public_text)?;
    let line = public_text.lines().nth(1).unwrap_or_default();
    Ok(format!("Public key (INDEX_PUBLIC_KEY): {line}"))
}

fn write_new(path: &Path, text: &str) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::io::Write::write_all(&mut file, text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn add(index_path: &Path, manifest_path: &Path, dir: &Path, base_url: &str) -> Outcome {
    let manifest: Manifest = read_json(manifest_path)?;
    if !is_valid_id(&manifest.id) {
        return Err(format!("'{}' is not a valid plugin id", manifest.id));
    }
    let mut index: Index = if index_path.exists() {
        read_json(index_path)?
    } else {
        Index::default()
    };
    if index.release(&manifest.id, &manifest.version).is_some() {
        return Err(format!(
            "{} {} is already in the index; release a new version",
            manifest.id, manifest.version
        ));
    }
    let files = release_files(&manifest, dir, base_url.trim_end_matches('/'))?;
    let release = Release {
        manifest: manifest.clone(),
        files,
    };
    match index.plugins.iter_mut().find(|p| p.id == manifest.id) {
        Some(plugin) => {
            plugin.releases.push(release);
            plugin.releases.sort_by(|a, b| {
                compare_versions(&a.manifest.version, &b.manifest.version)
            });
        }
        None => index.plugins.push(IndexedPlugin {
            id: manifest.id.clone(),
            releases: vec![release],
        }),
    }
    index.plugins.sort_by(|a, b| a.id.cmp(&b.id));
    index.sequence += 1;
    let text = serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?;
    std::fs::write(index_path, format!("{text}\n"))
        .map_err(|e| format!("{}: {e}", index_path.display()))?;
    Ok(format!(
        "Added {} {} (index sequence {}).",
        manifest.id, manifest.version, index.sequence
    ))
}

fn release_files(
    manifest: &Manifest,
    dir: &Path,
    base_url: &str,
) -> Result<Vec<ReleaseFile>, String> {
    let mut wanted: Vec<(String, Option<String>, PathBuf)> = Vec::new();
    if manifest.module {
        wanted.push((MODULE_FILE.to_string(), None, dir.join(MODULE_FILE)));
    }
    for helper in &manifest.helpers {
        for system in &helper.systems {
            let exe = if system.starts_with("windows-") {
                ".exe"
            } else {
                ""
            };
            let file = format!("{}-{system}{exe}", helper.program);
            wanted.push((
                format!("{}{exe}", helper.program),
                Some(system.clone()),
                dir.join(&file),
            ));
        }
    }
    if wanted.is_empty() {
        return Err("the manifest names no module and no helper".into());
    }
    wanted
        .into_iter()
        .map(|(name, system, path)| {
            let bytes =
                std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            Ok(ReleaseFile {
                name,
                system,
                url: format!("{base_url}/{file_name}"),
                size: bytes.len() as u64,
                sha256: Sha256::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            })
        })
        .collect()
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn sign(index_path: &Path) -> Outcome {
    let key_text = std::env::var("PLUGIN_INDEX_SIGNING_KEY")
        .map_err(|_| "PLUGIN_INDEX_SIGNING_KEY is not set".to_string())?;
    let secret = minisign::SecretKeyBox::from_string(&key_text)
        .and_then(|b| b.into_secret_key(password()))
        .map_err(|e| format!("the signing key could not be opened: {e}"))?;
    let bytes = std::fs::read(index_path)
        .map_err(|e| format!("{}: {e}", index_path.display()))?;
    let signature = minisign::sign(None, &secret, &bytes[..], None, None)
        .map_err(|e| e.to_string())?;
    let sig_path = PathBuf::from(format!("{}.minisig", index_path.display()));
    std::fs::write(&sig_path, signature.into_string())
        .map_err(|e| format!("{}: {e}", sig_path.display()))?;
    Ok(format!("Signed {}.", index_path.display()))
}

fn verify(index_path: &Path, key: &str) -> Outcome {
    let public = minisign::PublicKey::from_base64(key).map_err(|e| e.to_string())?;
    let sig_path = PathBuf::from(format!("{}.minisig", index_path.display()));
    let sig_text = std::fs::read_to_string(&sig_path)
        .map_err(|e| format!("{}: {e}", sig_path.display()))?;
    let signature =
        minisign::SignatureBox::from_string(&sig_text).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(index_path)
        .map_err(|e| format!("{}: {e}", index_path.display()))?;
    minisign::verify(
        &public,
        &signature,
        std::io::Cursor::new(&bytes),
        true,
        false,
        false,
    )
    .map_err(|e| format!("the signature does not match: {e}"))?;
    Ok("The signature matches.".into())
}
