//! Steam account identity, `loginusers.vdf` / `userdata` discovery, and multi-account subfolder
//! detection.
//!
//! Steam games identify users either by 32-bit Steam3 AccountID (used under `userdata/<id>/`) or
//! by 64-bit SteamID64 (`76561197960265728 + account_id`, used in `loginusers.vdf` and in many
//! games' `AppData`/`Documents` save folders). Both normalize to one [`SteamAccountId`], so global
//! labels and switches match everywhere.

use crate::models::{Provider, ProviderLibraryConfig};
use crate::vdf::parse_vdf;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Base offset between 64-bit SteamID64 (`[U:1:<id32>]`, individual universe=1, type=1) and
/// 32-bit Steam3 AccountID (`0x0110_0001_0000_0000`).
pub const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;

/// A Steam account as its canonical 32-bit AccountID (the `userdata/<id>` number). Made only by
/// [`SteamAccountId::parse`], which also accepts a SteamID64, so both spellings compare equal.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SteamAccountId(String);

impl SteamAccountId {
    /// A 17-digit SteamID64 or a positive, unpadded 32-bit AccountID; anything else is `None`.
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if is_steam_id64(text) {
            let id64 = text.parse::<u64>().ok()?;
            return Some(SteamAccountId((id64 - STEAM_ID64_BASE).to_string()));
        }
        if text.starts_with('0') {
            return None;
        }
        let id32 = text.parse::<u32>().ok()?;
        (id32 > 0).then(|| SteamAccountId(id32.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn steam_id64(&self) -> String {
        let id32 = self.0.parse::<u64>().unwrap_or_default();
        (STEAM_ID64_BASE + id32).to_string()
    }

    /// Id of the save root that holds this account's saves (`steam_<id>`).
    pub fn root_id(&self) -> String {
        format!("steam_{}", self.0)
    }

    /// Default label of that save root.
    pub fn root_label(&self) -> String {
        format!("Steam account {}", self.0)
    }
}

impl std::fmt::Display for SteamAccountId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// True when `raw` is a 17-digit individual SteamID64 (`7656119...`).
pub fn is_steam_id64(raw: &str) -> bool {
    let text = raw.trim();
    if text.len() != 17 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(id) = text.parse::<u64>() else {
        return false;
    };
    id > STEAM_ID64_BASE && (id - STEAM_ID64_BASE) <= u32::MAX as u64
}

/// A Steam account found on this PC in `config/loginusers.vdf` and/or `userdata/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSteamAccount {
    pub account: SteamAccountId,
    pub persona_name: Option<String>,
    pub account_name: Option<String>,
}

impl DiscoveredSteamAccount {
    fn new(account: SteamAccountId) -> Self {
        DiscoveredSteamAccount {
            account,
            persona_name: None,
            account_name: None,
        }
    }

    /// The name people know the account by: its persona, else its login name.
    pub fn display_name(&self) -> Option<&str> {
        self.persona_name
            .as_deref()
            .or(self.account_name.as_deref())
    }
}

/// The Steam name of `account` among the accounts found on this PC.
pub fn display_name_of<'a>(
    accounts: &'a [DiscoveredSteamAccount],
    account: &SteamAccountId,
) -> Option<&'a str> {
    accounts
        .iter()
        .find(|found| &found.account == account)?
        .display_name()
}

/// One account's save folder inside a game folder that keeps a folder per account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamAccountFolder {
    pub account: SteamAccountId,
    pub path: PathBuf,
}

/// Steam's `config/loginusers.vdf`: the accounts that signed in here, with their names.
pub fn parse_loginusers_vdf(raw: &str) -> Vec<DiscoveredSteamAccount> {
    let root = parse_vdf(raw);
    let Some(users) = root.block("users") else {
        return Vec::new();
    };
    let mut accounts: Vec<DiscoveredSteamAccount> = users
        .blocks()
        .filter(|(key, _)| is_steam_id64(key))
        .filter_map(|(key, user)| {
            let mut account = DiscoveredSteamAccount::new(SteamAccountId::parse(key)?);
            account.persona_name = standardize_name(user.text("PersonaName"));
            account.account_name = standardize_name(user.text("AccountName"));
            Some(account)
        })
        .collect();
    accounts.sort_by(|a, b| a.account.cmp(&b.account));
    accounts.dedup_by(|later, earlier| later.account == earlier.account);
    accounts
}

fn standardize_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

/// Accounts in one Steam folder: `loginusers.vdf` (with names) plus every `userdata/<id>`.
fn gather_accounts_in_steam_folder(
    steam_folder: &Path,
    found: &mut BTreeMap<SteamAccountId, DiscoveredSteamAccount>,
) {
    let loginusers = fs::read_to_string(steam_folder.join("config/loginusers.vdf"))
        .unwrap_or_default();
    for account in parse_loginusers_vdf(&loginusers) {
        let entry = found
            .entry(account.account.clone())
            .or_insert_with(|| DiscoveredSteamAccount::new(account.account.clone()));
        entry.persona_name = entry.persona_name.take().or(account.persona_name);
        entry.account_name = entry.account_name.take().or(account.account_name);
    }
    let userdata_ids = fs::read_dir(steam_folder.join("userdata"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            SteamAccountId::parse(&entry.file_name().to_string_lossy())
        });
    for account in userdata_ids {
        found
            .entry(account.clone())
            .or_insert_with(|| DiscoveredSteamAccount::new(account));
    }
}

/// Steam accounts on this PC, across all Steam library folders.
pub fn gather_steam_accounts(
    libraries: &[ProviderLibraryConfig],
) -> Vec<DiscoveredSteamAccount> {
    let mut found = BTreeMap::new();
    let steam_folders = libraries
        .iter()
        .filter(|library| library.provider == Provider::Steam)
        .flat_map(|library| &library.library_paths);
    for steam_folder in steam_folders {
        gather_accounts_in_steam_folder(steam_folder, &mut found);
    }
    found.into_values().collect()
}

/// The accounts known in one Steam folder (used to recognise 32-bit ids in save paths).
pub fn gather_known_steam_accounts(
    steam_folder: Option<&Path>,
) -> BTreeSet<SteamAccountId> {
    let mut found = BTreeMap::new();
    if let Some(folder) = steam_folder {
        gather_accounts_in_steam_folder(folder, &mut found);
    }
    found.into_keys().collect()
}

/// The account a save path belongs to: inside `userdata/<id>/`, or a folder named after a
/// SteamID64 or after an account known on this PC.
pub fn extract_steam_account(
    path: &Path,
    known_accounts: &BTreeSet<SteamAccountId>,
) -> Option<SteamAccountId> {
    let folders: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let in_userdata = folders
        .windows(2)
        .find(|pair| pair[0].eq_ignore_ascii_case("userdata"))
        .and_then(|pair| SteamAccountId::parse(&pair[1]));
    in_userdata.or_else(|| {
        folders
            .iter()
            .rev()
            .find_map(|folder| recognise_account_folder(folder, known_accounts))
    })
}

/// A folder name that is an account: a SteamID64, or the id of an account known on this PC.
/// Other numbers (save slots, dates) are not accounts.
fn recognise_account_folder(
    name: &str,
    known_accounts: &BTreeSet<SteamAccountId>,
) -> Option<SteamAccountId> {
    let account = SteamAccountId::parse(name)?;
    (is_steam_id64(name) || known_accounts.contains(&account)).then_some(account)
}

/// The per-account folders directly inside `folder`, when it holds two or more accounts
/// (one account folder alone is just where that game keeps its saves).
pub fn gather_steam_account_folders(
    folder: &Path,
    known_accounts: &BTreeSet<SteamAccountId>,
) -> Vec<SteamAccountFolder> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut account_folders: Vec<SteamAccountFolder> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !path.is_symlink())
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            let account = recognise_account_folder(&name, known_accounts)?;
            Some(SteamAccountFolder { account, path })
        })
        .collect();
    account_folders.sort_by(|a, b| a.path.cmp(&b.path));
    let distinct: BTreeSet<&SteamAccountId> =
        account_folders.iter().map(|f| &f.account).collect();
    if distinct.len() >= 2 {
        account_folders
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn id(raw: &str) -> SteamAccountId {
        SteamAccountId::parse(raw).unwrap()
    }

    #[test]
    fn steam_id64_and_account_id_convert_bidirectionally() {
        assert!(is_steam_id64("76561197960265839"));
        assert!(!is_steam_id64("76561197960265728"));
        assert!(!is_steam_id64("111"));
        assert_eq!(SteamAccountId::parse("76561197960265839"), Some(id("111")));
        assert_eq!(SteamAccountId::parse(" 111 "), Some(id("111")));
        assert_eq!(SteamAccountId::parse("0"), None);
        assert_eq!(SteamAccountId::parse("001"), None);
        assert_eq!(SteamAccountId::parse("abc"), None);
        assert_eq!(id("111").steam_id64(), "76561197960265839");
        assert_eq!(id("111").root_id(), "steam_111");
        assert_eq!(id("111").root_label(), "Steam account 111");
    }

    #[test]
    fn parses_loginusers_vdf_and_discovers_accounts() {
        let tmp = TempDir::new().unwrap();
        let steam = tmp.path().join("Steam");
        fs::create_dir_all(steam.join("config")).unwrap();
        fs::create_dir_all(steam.join("userdata/111")).unwrap();
        fs::create_dir_all(steam.join("userdata/222")).unwrap();
        fs::create_dir_all(steam.join("userdata/0")).unwrap();
        fs::write(
            steam.join("config/loginusers.vdf"),
            r#"
"users"
{
	"76561197960265839"
	{
		"AccountName"		"alice_acc"
		"PersonaName"		"Alice"
		"RememberPassword"		"1"
	}
	"76561197960266061"
	{
		"AccountName"		"charlie_acc"
		"PersonaName"		"Charlie \"C\""
	}
}
"#,
        )
        .unwrap();

        let libs = vec![ProviderLibraryConfig {
            provider: Provider::Steam,
            library_paths: vec![steam],
            enabled: true,
        }];
        let accounts = gather_steam_accounts(&libs);
        assert_eq!(accounts.len(), 3);
        assert_eq!(accounts[0].account, id("111"));
        assert_eq!(accounts[0].persona_name.as_deref(), Some("Alice"));
        assert_eq!(accounts[1].account, id("222"));
        assert_eq!(accounts[1].persona_name, None);
        assert_eq!(accounts[2].account, id("333"));
        assert_eq!(accounts[2].persona_name.as_deref(), Some("Charlie \"C\""));
    }

    #[test]
    fn splits_only_multiple_steam_account_subfolders() {
        let tmp = TempDir::new().unwrap();
        let known = BTreeSet::from([id("111"), id("222")]);

        // Single SteamID64 subfolder is NOT split.
        let single = tmp.path().join("single");
        fs::create_dir_all(single.join("76561197960265839")).unwrap();
        assert!(gather_steam_account_folders(&single, &known).is_empty());

        // Plain save slot folders (`0`, `1`, `001`) are NOT split.
        let slots = tmp.path().join("slots");
        fs::create_dir_all(slots.join("0")).unwrap();
        fs::create_dir_all(slots.join("1")).unwrap();
        fs::create_dir_all(slots.join("001")).unwrap();
        assert!(gather_steam_account_folders(&slots, &known).is_empty());

        // Two SteamID64 subfolders ARE split with canonical 32-bit IDs.
        let multi64 = tmp.path().join("multi64");
        fs::create_dir_all(multi64.join("76561197960265839")).unwrap();
        fs::create_dir_all(multi64.join("76561197960265950")).unwrap();
        let split = gather_steam_account_folders(&multi64, &BTreeSet::new());
        assert_eq!(
            split,
            vec![
                SteamAccountFolder {
                    account: id("111"),
                    path: multi64.join("76561197960265839")
                },
                SteamAccountFolder {
                    account: id("222"),
                    path: multi64.join("76561197960265950")
                },
            ]
        );

        // Two known 32-bit subfolders are also split.
        let multi32 = tmp.path().join("multi32");
        fs::create_dir_all(multi32.join("111")).unwrap();
        fs::create_dir_all(multi32.join("222")).unwrap();
        let split32 = gather_steam_account_folders(&multi32, &known);
        assert_eq!(split32.len(), 2);
    }

    #[test]
    fn extracts_steam_account_id_from_userdata_and_steamid64_paths() {
        let known = BTreeSet::from([id("111")]);
        assert_eq!(
            extract_steam_account(
                Path::new("/Steam/userdata/111/42/remote"),
                &BTreeSet::new()
            ),
            Some(id("111"))
        );
        assert_eq!(
            extract_steam_account(
                Path::new(
                    "/prefix/drive_c/users/steamuser/AppData/Roaming/EldenRing/76561197960265839"
                ),
                &BTreeSet::new()
            ),
            Some(id("111"))
        );
        assert_eq!(
            extract_steam_account(Path::new("/saves/111"), &known),
            Some(id("111"))
        );
        assert_eq!(
            extract_steam_account(Path::new("/saves/20241101"), &known),
            None,
            "a date is not an account"
        );
    }

    #[test]
    fn numbered_save_folders_are_not_split_into_accounts() {
        let tmp = TempDir::new().unwrap();
        let known = BTreeSet::from([id("111")]);
        for names in [
            ["20241101", "20241102"],
            ["10001", "10002"],
            ["111", "12345"],
        ] {
            let folder = tmp.path().join(names.join("_"));
            for name in names {
                fs::create_dir_all(folder.join(name)).unwrap();
            }
            assert!(
                gather_steam_account_folders(&folder, &known).is_empty(),
                "{names:?} are save slots or dates, not two Steam accounts"
            );
        }
    }
}
