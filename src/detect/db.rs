//! Save location database.
//!
//! SaveVault uses the community-maintained Ludusavi manifest (derived from PCGamingWiki,
//! MIT licensed) to know where tens of thousands of games keep their saves. The upstream
//! YAML is ~18 MB, so it is converted once into a compact gzip-compressed index that loads
//! in a fraction of a second, and refreshed with an HTTP conditional request.

use crate::files::{FileAccess, write_file_atomically};
use crate::net::http_agent;
use crate::providers::ascii_game_slug;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Upstream location of the manifest.
pub const MANIFEST_URL: &str = "https://raw.githubusercontent.com/mtkennerly/ludusavi-manifest/refs/heads/data/data/manifest.yaml";
const USER_AGENT: &str = concat!("savevault/", env!("CARGO_PKG_VERSION"));
const MAX_MANIFEST_BYTES: u64 = 96 * 1024 * 1024;

fn is_cache_fresh(checked: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now.signed_duration_since(checked)
        .to_std()
        .ok()
        .is_some_and(|age| age < REFRESH_AFTER)
}
const INDEX_FILE: &str = "save_locations.json.gz";
const META_FILE: &str = "save_locations.meta.json";
/// How long a cached copy is considered fresh before a conditional refresh is attempted.
pub const REFRESH_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// `when` constraint of a database path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DbWhen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
}

/// One path template of a game.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DbFile {
    pub path: String,
    #[serde(default)]
    pub save: bool,
    #[serde(default)]
    pub config: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<DbWhen>,
}

/// One game in the compact index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DbGame {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gog: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steam_extra: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gog_extra: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lutris: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub files: Vec<DbFile>,
    /// Windows registry keys holding saves (`HKEY_CURRENT_USER/Software/...`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registry: Vec<String>,
}

/// Bookkeeping stored next to the index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DbMeta {
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub fetched_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub game_count: usize,
    #[serde(default)]
    pub source_url: String,
    /// Bumped when the index gains fields, so an older cached index is rebuilt once.
    #[serde(default)]
    pub index_version: u32,
}

/// Version of the index layout written by this build (1 = registry keys are kept).
const INDEX_VERSION: u32 = 1;

/// In-memory database with lookup indexes.
#[derive(Debug, Clone, Default)]
pub struct SaveDb {
    pub games: Vec<DbGame>,
    pub meta: DbMeta,
    by_steam: HashMap<u64, usize>,
    by_gog: HashMap<u64, usize>,
    by_name: HashMap<String, usize>,
    by_lutris: HashMap<String, usize>,
    by_install_dir: HashMap<String, Vec<usize>>,
    /// Normalised titles (and aliases) with the game they belong to, for fuzzy matching.
    normalized: Vec<(String, usize)>,
}

/// How alike two normalised titles must be for a fuzzy match. High on purpose: a wrong match
/// would point SaveVault at another game's save folder.
const FUZZY_THRESHOLD: f64 = 0.94;
/// The runner-up must be clearly worse, or the match is ambiguous and dropped.
const FUZZY_MARGIN: f64 = 0.02;

/// Outcome of `update_database`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// Cached copy is recent; no request made.
    Fresh,
    /// Server confirmed the cached copy is current.
    NotModified,
    /// New copy downloaded and indexed.
    Updated { games: usize },
}

// ---- Upstream YAML shape -------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct RawId {
    #[serde(default)]
    id: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawIds {
    #[serde(default)]
    steam_extra: Vec<u64>,
    #[serde(default)]
    gog_extra: Vec<u64>,
    #[serde(default)]
    lutris: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawWhen {
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    store: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct RawFile {
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    when: Vec<RawWhen>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawGame {
    #[serde(default)]
    files: BTreeMap<String, Option<RawFile>>,
    #[serde(default)]
    registry: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(default)]
    steam: Option<RawId>,
    #[serde(default)]
    gog: Option<RawId>,
    #[serde(default)]
    id: Option<RawIds>,
    #[serde(default)]
    install_dir: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(default)]
    alias: Option<String>,
}

/// Normalized lookup key for a game title.
pub fn title_key(name: &str) -> String {
    let mut slug = ascii_game_slug(name);
    for junk in ["_tm_", "_r_"] {
        slug = slug.replace(junk, "_");
    }
    slug
}

/// Title keys to try for `name`, most specific first (strips edition / remaster wording).
pub fn title_key_variants(name: &str) -> Vec<String> {
    const TAILS: &[&str] = &[
        "_ultimate_edition",
        "_complete_edition",
        "_deluxe_edition",
        "_gold_edition",
        "_special_edition",
        "_legendary_edition",
        "_anniversary_edition",
        "_game_of_the_year_edition",
        "_game_of_the_year",
        "_goty_edition",
        "_goty",
        "_definitive_edition",
        "_enhanced_edition",
        "_directors_cut",
        "_director_s_cut",
        "_remastered",
        "_remaster",
        "_hd",
        "_prologue",
        "_demo",
        "_alpha",
        "_beta",
    ];
    let base = title_key(name);
    let mut out = vec![base.clone()];
    // Ludusavi's normalisation handles editions and years this list does not know about.
    let normalized = title_key(&super::title::normalize_title(name));
    if !normalized.is_empty() && !out.contains(&normalized) {
        out.push(normalized);
    }
    let mut cur = base;
    loop {
        let mut stripped = false;
        for tail in TAILS {
            if let Some(s) = cur.strip_suffix(tail)
                && !s.is_empty()
            {
                cur = s.to_string();
                if !out.contains(&cur) {
                    out.push(cur.clone());
                }
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    // "the_witcher_3_wild_hunt_remastered" -> also try without a leading article.
    if let Some(s) = out[0].strip_prefix("the_") {
        let s = s.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

impl SaveDb {
    /// Builds the lookup indexes for `games`.
    pub fn from_games(games: Vec<DbGame>, meta: DbMeta) -> Self {
        let mut db = SaveDb {
            games,
            meta,
            ..Default::default()
        };
        for (idx, g) in db.games.iter().enumerate() {
            if let Some(id) = g.steam {
                db.by_steam.insert(id, idx);
            }
            if let Some(id) = g.gog {
                db.by_gog.insert(id, idx);
            }
            if let Some(slug) = &g.lutris {
                db.by_lutris.insert(slug.to_lowercase(), idx);
            }
            db.by_name.entry(title_key(&g.title)).or_insert(idx);
            db.normalized
                .push((super::title::normalize_title(&g.title), idx));
            for alias in &g.aliases {
                db.by_name.entry(title_key(alias)).or_insert(idx);
                db.normalized
                    .push((super::title::normalize_title(alias), idx));
            }
            for dir in &g.install_dirs {
                db.by_install_dir
                    .entry(dir.to_lowercase())
                    .or_default()
                    .push(idx);
            }
        }
        // Secondary ids never override a primary id.
        for (idx, g) in db.games.iter().enumerate() {
            for id in &g.steam_extra {
                db.by_steam.entry(*id).or_insert(idx);
            }
            for id in &g.gog_extra {
                db.by_gog.entry(*id).or_insert(idx);
            }
        }
        db
    }

    /// Parses the upstream manifest YAML, keeping only games that list file locations.
    pub fn from_manifest_yaml(yaml: &[u8]) -> Result<Self> {
        let raw: BTreeMap<String, RawGame> = serde_norway::from_slice(yaml)
            .context("Could not parse the save location manifest")?;

        // An alias may point at another alias; follow the chain to the entry that has files.
        let resolve = |start: &str| -> String {
            let mut current = start;
            for _ in 0..32 {
                match raw.get(current).and_then(|g| g.alias.as_deref()) {
                    Some(next) if next != current => current = next,
                    _ => break,
                }
            }
            current.to_string()
        };
        let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
        for (title, game) in &raw {
            if let Some(target) = &game.alias {
                aliases
                    .entry(resolve(target))
                    .or_default()
                    .push(title.clone());
            }
        }

        let mut games = Vec::new();
        for (title, game) in raw {
            if game.files.is_empty() && game.registry.is_empty() {
                continue;
            }
            let files: Vec<DbFile> = game
                .files
                .into_iter()
                .map(|(path, f)| {
                    let f = f.unwrap_or_default();
                    DbFile {
                        path,
                        save: f.tags.iter().any(|t| t == "save"),
                        config: f.tags.iter().any(|t| t == "config"),
                        when: f
                            .when
                            .into_iter()
                            .map(|w| DbWhen {
                                os: w.os,
                                store: w.store,
                            })
                            .collect(),
                    }
                })
                .collect();
            let ids = game.id.unwrap_or_default();
            games.push(DbGame {
                aliases: aliases.remove(&title).unwrap_or_default(),
                title,
                steam: game.steam.and_then(|s| s.id),
                gog: game.gog.and_then(|s| s.id),
                steam_extra: ids.steam_extra,
                gog_extra: ids.gog_extra,
                lutris: ids.lutris,
                install_dirs: game.install_dir.into_keys().collect(),
                files,
                registry: game.registry.into_keys().collect(),
            });
        }
        if games.is_empty() {
            bail!("The save location manifest contained no games");
        }
        let meta = DbMeta {
            game_count: games.len(),
            source_url: MANIFEST_URL.to_string(),
            ..Default::default()
        };
        Ok(Self::from_games(games, meta))
    }

    pub fn len(&self) -> usize {
        self.games.len()
    }

    pub fn is_empty(&self) -> bool {
        self.games.is_empty()
    }

    pub fn by_steam_id(&self, id: u64) -> Option<&DbGame> {
        self.by_steam.get(&id).map(|&i| &self.games[i])
    }

    pub fn by_gog_id(&self, id: u64) -> Option<&DbGame> {
        self.by_gog.get(&id).map(|&i| &self.games[i])
    }

    pub fn by_lutris_slug(&self, slug: &str) -> Option<&DbGame> {
        self.by_lutris
            .get(&slug.to_lowercase())
            .map(|&i| &self.games[i])
    }

    /// Looks a game up by title, tolerating edition / remaster suffixes.
    pub fn by_title(&self, name: &str) -> Option<&DbGame> {
        title_key_variants(name)
            .iter()
            .find_map(|k| self.by_name.get(k))
            .map(|&i| &self.games[i])
    }

    /// Finds the game whose title is almost, but not exactly, `name` (a typo, a missing
    /// article, "II" against "2" is *not* close enough). Returns nothing when two different
    /// games are about equally close.
    pub fn by_title_fuzzy(&self, name: &str) -> Option<&DbGame> {
        let wanted = super::title::normalize_title(name);
        // Short titles are too easy to confuse ("Doom" / "Room").
        if wanted.chars().count() < 6 {
            return None;
        }
        let mut best: Option<(f64, usize)> = None;
        let mut runner_up = 0.0f64;
        for (title, idx) in &self.normalized {
            let score = super::title::jaro_winkler(&wanted, title);
            match best {
                Some((top, top_idx)) if score > top => {
                    if top_idx != *idx {
                        runner_up = top;
                    }
                    best = Some((score, *idx));
                }
                Some((_, top_idx)) if top_idx != *idx && score > runner_up => {
                    runner_up = score
                }
                None => best = Some((score, *idx)),
                _ => {}
            }
        }
        let (score, idx) = best?;
        (score >= FUZZY_THRESHOLD && score - runner_up >= FUZZY_MARGIN)
            .then(|| &self.games[idx])
    }

    /// The entry for `name` in a small manifest shipped with one game (a "secondary manifest"):
    /// by title when it matches, otherwise the only entry there is.
    pub fn entry_for_single_game(&self, name: &str) -> Option<&DbGame> {
        self.by_title(name).or(match self.games.as_slice() {
            [only] => Some(only),
            _ => None,
        })
    }

    /// Looks a game up by its install folder name, only when that name is unambiguous.
    pub fn by_install_dir_name(&self, dir_name: &str) -> Option<&DbGame> {
        match self.by_install_dir.get(&dir_name.to_lowercase()) {
            Some(list) if list.len() == 1 => Some(&self.games[list[0]]),
            _ => None,
        }
    }

    /// Writes the compact index + metadata into `dir`. Each file is written whole to a
    /// temporary file of its own and renamed into place, so a second SaveVault or a power cut
    /// never leaves a half-written index.
    pub fn save_to_dir(&self, dir: &Path) -> Result<()> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        serde_json::to_writer(&mut encoder, &self.games)?;
        let index = encoder.finish()?;
        write_file_atomically(&dir.join(INDEX_FILE), &index, FileAccess::KeepExisting)?;
        write_file_atomically(
            &dir.join(META_FILE),
            serde_json::to_string_pretty(&self.meta)?.as_bytes(),
            FileAccess::KeepExisting,
        )?;
        Ok(())
    }

    /// The cached database, or `None` when there is none or it is damaged. Damage is a
    /// warning in the log; the next update downloads the database again.
    pub fn load_cached(dir: &Path) -> Option<Self> {
        match Self::load_from_dir(dir) {
            Ok(db) => db,
            Err(err) => {
                tracing::warn!(
                    "{err:#}; the save location database is downloaded again"
                );
                None
            }
        }
    }

    /// Loads the compact index from `dir`, if one was cached there.
    pub fn load_from_dir(dir: &Path) -> Result<Option<Self>> {
        let Some(games) = read_index_games(dir)? else {
            return Ok(None);
        };
        let meta = read_meta(dir);
        Ok(Some(Self::from_games(games, meta)))
    }
}

/// The games of the index cached in `dir`; `None` when none was cached.
fn read_index_games(dir: &Path) -> Result<Option<Vec<DbGame>>> {
    let index = dir.join(INDEX_FILE);
    if !index.is_file() {
        return Ok(None);
    }
    let file = File::open(&index)
        .with_context(|| format!("Failed to open {}", index.display()))?;
    let games: Vec<DbGame> = serde_json::from_reader(BufReader::new(GzDecoder::new(
        file,
    )))
    .with_context(|| format!("Corrupt save location index {}", index.display()))?;
    Ok(Some(games))
}

fn read_meta(dir: &Path) -> DbMeta {
    fs::read_to_string(dir.join(META_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Default cache folder for the database (inside `SAVEVAULT_DATA_DIR` when set).
pub fn default_db_dir() -> PathBuf {
    crate::config::default_data_dir().join("detection")
}

/// When the cached database is checked against the published one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// Ask now (a conditional request: an unchanged manifest costs a few hundred bytes).
    Now,
    /// Ask only once the cache is older than [`REFRESH_AFTER`].
    WhenStale,
}

/// Downloads / refreshes the cached database in `dir`.
pub fn update_database(dir: &Path, refresh: Refresh) -> Result<UpdateOutcome> {
    update_database_from(dir, MANIFEST_URL, refresh)
}

/// Same as [`update_database`] with an explicit source URL.
pub fn update_database_from(
    dir: &Path,
    url: &str,
    refresh: Refresh,
) -> Result<UpdateOutcome> {
    let mut meta = read_meta(dir);
    // An index written by an older build lacks newer fields: fetch it afresh once. One that
    // cannot be read is no cache either: "not modified" would keep it for ever.
    let outdated = meta.index_version < INDEX_VERSION;
    let have_index = !outdated && matches!(read_index_games(dir), Ok(Some(_)));

    if refresh == Refresh::WhenStale
        && have_index
        && let Some(checked) = meta.checked_at.or(meta.fetched_at)
        && is_cache_fresh(checked, Utc::now())
    {
        return Ok(UpdateOutcome::Fresh);
    }

    let agent = http_agent();
    let mut req = agent.get(url).header("User-Agent", USER_AGENT);
    if have_index && let Some(etag) = &meta.etag {
        req = req.header("If-None-Match", etag);
    }
    let mut resp = req.call().map_err(|e| {
        anyhow::anyhow!("Could not download the save location database: {e}")
    })?;

    if resp.status().as_u16() == 304 {
        meta.checked_at = Some(Utc::now());
        write_file_atomically(
            &dir.join(META_FILE),
            serde_json::to_string_pretty(&meta)?.as_bytes(),
            FileAccess::KeepExisting,
        )?;
        return Ok(UpdateOutcome::NotModified);
    }

    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let mut body = Vec::new();
    resp.body_mut()
        .with_config()
        .limit(MAX_MANIFEST_BYTES)
        .reader()
        .read_to_end(&mut body)
        .context("Download of the save location database was interrupted")?;

    let mut db = SaveDb::from_manifest_yaml(&body)?;
    db.meta.etag = etag;
    db.meta.fetched_at = Some(Utc::now());
    db.meta.checked_at = Some(Utc::now());
    db.meta.source_url = url.to_string();
    db.meta.index_version = INDEX_VERSION;
    db.save_to_dir(dir)?;
    Ok(UpdateOutcome::Updated { games: db.len() })
}

/// Converts a manifest YAML file on disk into the cached index (offline import).
pub fn import_manifest_file(yaml_path: &Path, dir: &Path) -> Result<usize> {
    let body = fs::read(yaml_path)
        .with_context(|| format!("Failed to read {}", yaml_path.display()))?;
    let mut db = SaveDb::from_manifest_yaml(&body)?;
    db.meta.fetched_at = Some(Utc::now());
    db.meta.checked_at = Some(Utc::now());
    db.meta.source_url = yaml_path.display().to_string();
    db.meta.index_version = INDEX_VERSION;
    db.save_to_dir(dir)?;
    Ok(db.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const SAMPLE: &str = r#"
"Elden Ring":
  files:
    "<winAppData>/EldenRing/<storeUserId>":
      tags: [save]
      when:
        - os: windows
    "<winAppData>/EldenRing/GraphicsConfig.xml":
      tags: [config]
      when:
        - os: windows
  installDir:
    "ELDEN RING": {}
  steam:
    id: 1245620
"No Files Game":
  steam:
    id: 5
"Klaus":
  files:
    "<base>/save": {}
  id:
    steamExtra: [77, 78]
    lutris: klaus-game
"-KLAUS-":
  alias: Klaus
"#;

    #[test]
    fn parses_manifest_and_indexes_ids_titles_and_aliases() {
        let db = SaveDb::from_manifest_yaml(SAMPLE.as_bytes()).unwrap();
        assert_eq!(db.len(), 2, "games without file info are dropped");

        let er = db.by_steam_id(1245620).unwrap();
        assert_eq!(er.title, "Elden Ring");
        assert_eq!(er.files.len(), 2);
        assert!(
            er.files
                .iter()
                .any(|f| f.save && f.path.ends_with("<storeUserId>"))
        );
        assert!(er.files.iter().any(|f| f.config && !f.save));
        assert_eq!(er.files[0].when[0].os.as_deref(), Some("windows"));

        assert_eq!(db.by_title("ELDEN RING").unwrap().title, "Elden Ring");
        assert_eq!(
            db.by_install_dir_name("elden ring").unwrap().title,
            "Elden Ring"
        );
        assert_eq!(db.by_steam_id(78).unwrap().title, "Klaus");
        assert_eq!(db.by_lutris_slug("Klaus-Game").unwrap().title, "Klaus");
        assert_eq!(db.by_title("-KLAUS-").unwrap().title, "Klaus");
        assert!(db.by_steam_id(5).is_none());
    }

    #[test]
    fn title_variants_strip_editions() {
        let v = title_key_variants("The Witcher 3: Wild Hunt Remastered");
        assert_eq!(v[0], "the_witcher_3_wild_hunt_remastered");
        assert!(v.contains(&"the_witcher_3_wild_hunt".to_string()));
        let v = title_key_variants("Dragon Age: Origins - Ultimate Edition");
        assert!(v.contains(&"dragon_age_origins".to_string()));
    }

    #[test]
    fn index_roundtrips_through_cache_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut db = SaveDb::from_manifest_yaml(SAMPLE.as_bytes()).unwrap();
        db.meta.etag = Some("\"abc\"".into());
        db.save_to_dir(tmp.path()).unwrap();
        let loaded = SaveDb::load_from_dir(tmp.path()).unwrap().unwrap();
        assert_eq!(loaded.games, db.games);
        assert_eq!(loaded.meta.etag.as_deref(), Some("\"abc\""));
        assert!(loaded.by_steam_id(1245620).is_some());
        assert!(
            SaveDb::load_from_dir(&tmp.path().join("nope"))
                .unwrap()
                .is_none()
        );
    }

    /// A one-request web server on this PC: answers `304` to a request that sends
    /// `If-None-Match`, and `200` with `body` to one that does not. Its thread returns
    /// whether the request was conditional, or `None` when no request came within 3 seconds.
    fn serve_manifest_once(
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<Option<bool>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/manifest.yaml", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return None,
                }
            };
            stream.set_nonblocking(false).unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
            let conditional = request.contains("if-none-match");
            let reply = if conditional {
                "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n"
                    .to_string()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            stream.write_all(reply.as_bytes()).unwrap();
            Some(conditional)
        });
        (url, server)
    }

    /// A cache folder whose index is damaged but whose notes say it is current.
    fn cache_with_damaged_index(dir: &Path) {
        let mut db = SaveDb::from_manifest_yaml(SAMPLE.as_bytes()).unwrap();
        db.meta.etag = Some("\"v1\"".into());
        db.meta.checked_at = Some(Utc::now());
        db.meta.index_version = INDEX_VERSION;
        db.save_to_dir(dir).unwrap();
        let index = dir.join(INDEX_FILE);
        let whole = fs::read(&index).unwrap();
        fs::write(&index, &whole[..whole.len() / 2]).unwrap();
    }

    #[test]
    fn a_damaged_cached_index_is_downloaded_again_when_the_server_says_not_modified() {
        let tmp = tempfile::TempDir::new().unwrap();
        cache_with_damaged_index(tmp.path());
        let (url, server) = serve_manifest_once(SAMPLE);

        let outcome = update_database_from(tmp.path(), &url, Refresh::Now).unwrap();

        assert_eq!(
            server.join().unwrap(),
            Some(false),
            "asked about the damaged copy"
        );
        assert_eq!(outcome, UpdateOutcome::Updated { games: 2 });
        assert!(SaveDb::load_from_dir(tmp.path()).unwrap().is_some());
    }

    #[test]
    fn a_damaged_cached_index_is_not_counted_as_recent() {
        let tmp = tempfile::TempDir::new().unwrap();
        cache_with_damaged_index(tmp.path());
        let (url, server) = serve_manifest_once(SAMPLE);

        let outcome =
            update_database_from(tmp.path(), &url, Refresh::WhenStale).unwrap();

        assert_eq!(server.join().unwrap(), Some(false));
        assert_eq!(outcome, UpdateOutcome::Updated { games: 2 });
    }

    #[test]
    fn a_damaged_cached_index_loads_as_no_database_instead_of_an_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        cache_with_damaged_index(tmp.path());

        assert!(SaveDb::load_from_dir(tmp.path()).is_err());
        assert!(SaveDb::load_cached(tmp.path()).is_none());
    }

    #[test]
    fn saving_the_index_does_not_depend_on_a_fixed_temporary_name() {
        let tmp = tempfile::TempDir::new().unwrap();
        let db = SaveDb::from_manifest_yaml(SAMPLE.as_bytes()).unwrap();
        // What an older version used as its temporary file, left in the way.
        fs::create_dir(tmp.path().join(format!("{INDEX_FILE}.tmp"))).unwrap();

        db.save_to_dir(tmp.path()).unwrap();
        db.save_to_dir(tmp.path()).unwrap();

        assert!(SaveDb::load_from_dir(tmp.path()).unwrap().is_some());
        let leftovers = fs::read_dir(tmp.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".sgm_tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn future_checked_timestamp_is_not_treated_as_fresh() {
        let now = Utc::now();
        assert!(is_cache_fresh(now - chrono::Duration::days(1), now));
        assert!(!is_cache_fresh(now - chrono::Duration::days(8), now));
        assert!(!is_cache_fresh(now + chrono::Duration::hours(1), now));
    }
}
