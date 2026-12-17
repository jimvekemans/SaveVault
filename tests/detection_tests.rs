//! Where SaveVault believes a game keeps its saves, and what a scan does to the games the
//! player already tracks: shipped manifests stay inside the game, a rescan keeps the
//! player's choices, and two different titles never share one id.

use save_game_manager::config::default_config;
use save_game_manager::context::HostDirs;
use save_game_manager::detect::db::SaveDb;
use save_game_manager::detect::{
    AUTO_ENABLE_CONFIDENCE, ConfigRoots, Detection, detect_game_on, measure_root,
    merge_scan_results_on, scan_installed_games_on,
};
use save_game_manager::models::{
    AppConfig, DetectionSource, GameEntry, GameId, Provider, ProviderLibraryConfig,
    RemoteMode,
};
use save_game_manager::overwrite::RunningGames;
use save_game_manager::portability::reinstate_full_structure;
use save_game_manager::providers::{scan_provider_libraries_on, slugify_game_name};
use save_game_manager::sync_engine::{SyncOptions, sync_games};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A game somebody installed by hand, with the manifest it ships in its own folder.
fn game_shipping_manifest(tmp: &TempDir, manifest: &str) -> (GameEntry, PathBuf) {
    let install = tmp.path().join("games/Indie Thing");
    write(&install.join("bin/game.bin"), "x");
    write(&install.join(".ludusavi.yaml"), manifest);
    let game = GameEntry {
        id: GameId::new("other:indie_thing"),
        name: "Indie Thing".to_string(),
        game_slug: "indie_thing".to_string(),
        provider: Provider::Other,
        install_dir: Some(install.clone()),
        enabled: true,
        ..Default::default()
    };
    (game, install)
}

fn host_in(tmp: &TempDir) -> HostDirs {
    HostDirs::under(&tmp.path().join("home"))
}

fn detected_paths(det: &Detection) -> Vec<PathBuf> {
    det.saves.iter().map(|root| root.path.clone()).collect()
}

fn is_trusted(det: &Detection) -> bool {
    det.has_location() && det.info.confidence >= AUTO_ENABLE_CONFIDENCE
}

#[test]
fn a_manifest_shipped_with_a_game_cannot_name_an_absolute_folder() {
    let tmp = TempDir::new().unwrap();
    let private = tmp.path().join("private/.ssh");
    write(&private.join("id_ed25519"), "SECRET");
    let manifest = format!(
        "Indie Thing:\n  files:\n    {}:\n      tags: [save]\n",
        private.display()
    );
    let (game, _) = game_shipping_manifest(&tmp, &manifest);

    let det = detect_game_on(&host_in(&tmp), &game, None);

    assert!(!is_trusted(&det), "trusted {:?}", detected_paths(&det));
    assert!(det.saves.is_empty(), "{:?}", detected_paths(&det));
    assert!(det.alternatives.iter().all(|c| c.path != private));
}

#[test]
fn a_manifest_shipped_with_a_game_cannot_climb_out_of_it_with_dot_dot() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("private/.ssh/id_ed25519"), "SECRET");
    let manifest =
        "Indie Thing:\n  files:\n    <base>/../../private/.ssh:\n      tags: [save]\n";
    let (game, _) = game_shipping_manifest(&tmp, manifest);

    let det = detect_game_on(&host_in(&tmp), &game, None);

    assert!(det.saves.is_empty(), "{:?}", detected_paths(&det));
    assert!(det.alternatives.is_empty(), "{:?}", det.alternatives);
}

#[test]
fn a_manifest_shipped_with_a_game_naming_the_home_folder_only_suggests_it() {
    let tmp = TempDir::new().unwrap();
    let host = host_in(&tmp);
    write(&host.home.join(".ssh/id_ed25519"), "SECRET");
    let manifest = "Indie Thing:\n  files:\n    <home>/.ssh:\n      tags: [save]\n";
    let (game, _) = game_shipping_manifest(&tmp, manifest);

    let det = detect_game_on(&host, &game, None);

    assert!(!is_trusted(&det), "trusted {:?}", detected_paths(&det));
    assert_eq!(detected_paths(&det), vec![host.home.join(".ssh")]);
    assert!(
        det.info.reason.contains("outside the game"),
        "{}",
        det.info.reason
    );
}

#[test]
fn a_game_with_a_folder_of_its_own_ignores_what_its_manifest_names_outside() {
    let tmp = TempDir::new().unwrap();
    let host = host_in(&tmp);
    write(&host.home.join(".ssh/id_ed25519"), "SECRET");
    let manifest = "Indie Thing:\n  files:\n    <base>/userdata:\n      tags: [save]\n    <home>/.ssh:\n      tags: [save]\n";
    let (game, install) = game_shipping_manifest(&tmp, manifest);
    write(&install.join("userdata/profile1.dat"), "progress");

    let det = detect_game_on(&host, &game, None);

    assert!(is_trusted(&det));
    assert_eq!(detected_paths(&det), vec![install.join("userdata")]);
    assert!(
        det.alternatives
            .iter()
            .any(|c| c.path == host.home.join(".ssh"))
    );
}

#[test]
fn a_manifest_shipped_with_a_game_cannot_claim_a_whole_shared_folder() {
    let tmp = TempDir::new().unwrap();
    let host = host_in(&tmp);
    write(&host.home.join("notes.txt"), "private");
    let manifest = "Indie Thing:\n  files:\n    <home>:\n      tags: [save]\n";
    let (game, _) = game_shipping_manifest(&tmp, manifest);

    let det = detect_game_on(&host, &game, None);

    assert!(det.saves.is_empty(), "{:?}", detected_paths(&det));
    assert!(det.alternatives.iter().all(|c| c.path != host.home));
}

#[cfg(unix)]
#[test]
fn a_link_inside_a_game_that_leads_out_of_it_is_only_a_suggestion() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("private/.ssh/id_ed25519"), "SECRET");
    let manifest = "Indie Thing:\n  files:\n    <base>/saves:\n      tags: [save]\n";
    let (game, install) = game_shipping_manifest(&tmp, manifest);
    std::os::unix::fs::symlink(tmp.path().join("private/.ssh"), install.join("saves"))
        .unwrap();

    let det = detect_game_on(&host_in(&tmp), &game, None);

    assert!(!is_trusted(&det), "trusted {:?}", detected_paths(&det));
}

#[test]
fn the_main_database_cannot_name_an_absolute_folder_either() {
    let tmp = TempDir::new().unwrap();
    let private = tmp.path().join("private/.ssh");
    write(&private.join("id_ed25519"), "SECRET");
    let (game, install) = game_shipping_manifest(&tmp, "Other Game:\n  files: {}\n");
    fs::remove_file(install.join(".ludusavi.yaml")).unwrap();
    let main = SaveDb::from_manifest_yaml(
        format!(
            "Indie Thing:\n  files:\n    {}:\n      tags: [save]\n",
            private.display()
        )
        .as_bytes(),
    )
    .unwrap();

    let det = detect_game_on(&host_in(&tmp), &game, Some(&main));

    assert!(det.saves.is_empty(), "{:?}", detected_paths(&det));
}

#[test]
fn a_manifest_shipped_with_a_game_that_is_far_too_large_is_ignored() {
    let tmp = TempDir::new().unwrap();
    let manifest = format!(
        "Indie Thing:\n  files:\n    <base>/userdata:\n      tags: [save]\n# {}\n",
        "padding ".repeat(200_000)
    );
    let (game, install) = game_shipping_manifest(&tmp, &manifest);
    write(&install.join("userdata/profile1.dat"), "progress");

    let det = detect_game_on(&host_in(&tmp), &game, None);

    assert_ne!(
        det.info.source,
        DetectionSource::Database,
        "{}",
        det.info.reason
    );
}

#[test]
fn a_manifest_shipped_with_a_game_still_names_folders_inside_it() {
    let tmp = TempDir::new().unwrap();
    let manifest = "Indie Thing:\n  files:\n    <base>/userdata:\n      tags: [save]\n";
    let (game, install) = game_shipping_manifest(&tmp, manifest);
    write(&install.join("userdata/profile1.dat"), "progress");

    let det = detect_game_on(&host_in(&tmp), &game, None);

    assert_eq!(det.info.source, DetectionSource::Database);
    assert!(is_trusted(&det));
    assert_eq!(detected_paths(&det), vec![install.join("userdata")]);
}

/// A game found by a scan, with the folder its saves are expected in not made yet.
fn scanned_game_waiting_for_saves(tmp: &TempDir) -> (GameEntry, Detection) {
    let manifest = "Indie Thing:\n  files:\n    <base>/userdata:\n      tags: [save]\n";
    let (game, _) = game_shipping_manifest(tmp, manifest);
    let det = detect_game_on(&host_in(tmp), &game, None);
    (game, det)
}

fn config_in(tmp: &TempDir) -> AppConfig {
    let mut config = default_config();
    config.local_repo_path = tmp.path().join("repo");
    config
}

#[test]
fn a_rescan_keeps_a_game_the_player_switched_off() {
    let tmp = TempDir::new().unwrap();
    let (found, det) = scanned_game_waiting_for_saves(&tmp);
    assert!(det.has_location(), "the expected folder is known");
    let mut tracked = found.clone();
    tracked.save_dir = det.saves[0].path.clone();
    tracked.detection = Some(det.info.clone());
    tracked.enabled = false;
    let mut config = config_in(&tmp);
    config.games.push(tracked);

    let summary =
        merge_scan_results_on(&host_in(&tmp), &mut config, vec![(found, det)]);

    assert!(
        !config.games[0].enabled,
        "the rescan switched protection back on"
    );
    assert!(summary.located.is_empty(), "{:?}", summary.located);
}

#[test]
fn a_rescan_switches_on_a_game_that_was_only_a_placeholder() {
    let tmp = TempDir::new().unwrap();
    let (found, det) = scanned_game_waiting_for_saves(&tmp);
    let mut placeholder = found.clone();
    placeholder.install_dir = None;
    placeholder.enabled = false;
    placeholder.save_dir = PathBuf::new();
    let mut config = config_in(&tmp);
    config.games.push(placeholder);

    let summary =
        merge_scan_results_on(&host_in(&tmp), &mut config, vec![(found, det)]);

    assert!(config.games[0].enabled);
    assert_eq!(summary.located, vec![GameId::new("other:indie_thing")]);
}

#[test]
fn a_rescan_reports_a_game_that_moved_to_a_found_folder_without_switching_it_on() {
    let tmp = TempDir::new().unwrap();
    let (found, _) = scanned_game_waiting_for_saves(&tmp);
    let mut tracked = found.clone();
    tracked.save_dir = tmp.path().join("gone/userdata");
    tracked.enabled = false;
    let mut config = config_in(&tmp);
    config.games.push(tracked);
    write(
        &found
            .install_dir
            .clone()
            .unwrap()
            .join("userdata/profile1.dat"),
        "x",
    );
    let host = host_in(&tmp);
    let det = detect_game_on(&host, &found, None);

    let summary = merge_scan_results_on(&host, &mut config, vec![(found, det)]);

    assert!(!config.games[0].enabled);
    assert_eq!(summary.located, vec![GameId::new("other:indie_thing")]);
}

#[test]
fn titles_that_differ_only_in_letters_outside_ascii_get_different_slugs() {
    let first = slugify_game_name("Дота 2");
    let second = slugify_game_name("Герои 2");

    assert_ne!(first, second);
    assert!(first.starts_with("2_"), "{first}");
}

#[test]
fn symbols_and_edition_words_do_not_change_a_slug() {
    for (title, slug) in [
        ("DARK SOULS™ III", "dark_souls_iii"),
        ("Assassin’s Creed® Odyssey", "assassin_s_creed_odyssey"),
        ("Hades - Definitive Edition", "hades"),
        ("  Elden   Ring ", "elden_ring"),
    ] {
        assert_eq!(slugify_game_name(title), slug, "{title}");
    }
}

#[test]
fn a_slug_that_dropped_a_letter_says_so_with_a_short_hash_of_it() {
    let slug = slugify_game_name("Pokémon Red");

    assert!(slug.starts_with("pok_mon_red_"), "{slug}");
    assert_eq!(slugify_game_name("pokémon red"), slug);
    assert_eq!(slugify_game_name("Pokémon Red - Definitive Edition"), slug);
    assert_ne!(slugify_game_name("Pokámon Red"), slug);
}

fn steam_library_with(
    tmp: &TempDir,
    apps: &[(&str, &str)],
) -> Vec<ProviderLibraryConfig> {
    let steam = tmp.path().join("steam");
    for (app_id, title) in apps {
        write(
            &steam.join(format!("steamapps/appmanifest_{app_id}.acf")),
            &format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\"{app_id}\"\n\t\"name\"\t\"{title}\"\n\t\"installdir\"\t\"dir{app_id}\"\n}}\n"
            ),
        );
        write(
            &steam.join(format!("steamapps/common/dir{app_id}/game.bin")),
            "x",
        );
    }
    vec![ProviderLibraryConfig {
        provider: Provider::Steam,
        library_paths: vec![steam],
        enabled: true,
    }]
}

fn scan(tmp: &TempDir, libraries: &[ProviderLibraryConfig]) -> Vec<GameEntry> {
    scan_installed_games_on(&host_in(tmp), libraries, None, ConfigRoots::Skip)
        .into_iter()
        .map(|(game, _)| game)
        .collect()
}

#[test]
fn two_installed_games_with_titles_in_another_alphabet_are_both_found() {
    let tmp = TempDir::new().unwrap();
    let libraries = steam_library_with(&tmp, &[("570", "Дота 2"), ("123", "Герои 2")]);

    let games = scan(&tmp, &libraries);

    let mut names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["Герои 2", "Дота 2"]);
    assert_ne!(games[0].id, games[1].id);
}

#[test]
fn two_installed_games_with_the_same_title_are_both_found() {
    let tmp = TempDir::new().unwrap();
    let libraries = steam_library_with(&tmp, &[("1000", "Hades"), ("2000", "Hades")]);

    let games = scan(&tmp, &libraries);

    let mut app_ids: Vec<&str> =
        games.iter().filter_map(|g| g.app_id.as_deref()).collect();
    app_ids.sort_unstable();
    assert_eq!(
        app_ids,
        vec!["1000", "2000"],
        "{:?}",
        games.iter().map(|g| &g.id).collect::<Vec<_>>()
    );
    assert_ne!(games[0].id, games[1].id);
    assert_ne!(games[0].game_slug, games[1].game_slug);
}

#[test]
fn a_game_tracked_under_its_old_id_is_found_again_without_being_renamed() {
    let tmp = TempDir::new().unwrap();
    let libraries = steam_library_with(&tmp, &[("570", "Дота 2"), ("123", "Герои 2")]);
    let mut config = config_in(&tmp);
    let mut tracked = GameEntry {
        id: GameId::new("steam:2"),
        name: "Дота 2".to_string(),
        game_slug: "2".to_string(),
        provider: Provider::Steam,
        app_id: Some("570".to_string()),
        save_dir: tmp.path().join("saves/dota"),
        enabled: true,
        ..Default::default()
    };
    tracked.install_dir = Some(tmp.path().join("old/install"));
    config.games.push(tracked);
    let host = host_in(&tmp);
    let scanned = scan_installed_games_on(&host, &libraries, None, ConfigRoots::Skip);

    let summary = merge_scan_results_on(&host, &mut config, scanned);

    assert_eq!(
        config.games.len(),
        2,
        "{:?}",
        config.games.iter().map(|g| &g.id).collect::<Vec<_>>()
    );
    let dota = config.games.iter().find(|g| g.name == "Дота 2").unwrap();
    assert_eq!(
        (dota.id.as_str(), dota.game_slug.as_str()),
        ("steam:2", "2")
    );
    assert_eq!(
        dota.install_dir.as_deref(),
        Some(tmp.path().join("steam/steamapps/common/dir570").as_path())
    );
    let other = config.games.iter().find(|g| g.name == "Герои 2").unwrap();
    assert_ne!(other.id, dota.id);
    assert_eq!(summary.added, vec![other.id.clone()]);
}

#[test]
fn a_game_ignored_under_its_old_id_stays_ignored() {
    let tmp = TempDir::new().unwrap();
    let libraries = steam_library_with(&tmp, &[("570", "Дота 2")]);
    let mut config = config_in(&tmp);
    config.ignored_game_ids.push(GameId::new("steam:2"));
    let host = host_in(&tmp);
    let scanned = scan_installed_games_on(&host, &libraries, None, ConfigRoots::Skip);

    let summary = merge_scan_results_on(&host, &mut config, scanned);

    assert!(config.games.is_empty());
    assert!(summary.added.is_empty());
}

/// Heroic's Epic library as Heroic lays it out: the games in `Games/Heroic`, and the list of
/// them in legendary's `installed.json` (which also names where each one lives).
fn heroic_with_epic_games(tmp: &TempDir, titles: &[&str]) -> (PathBuf, PathBuf) {
    let host = host_in(tmp);
    let games_folder = host.home.join("Games/Heroic");
    let legendary = host.config.join("heroic/legendaryConfig/legendary");
    let mut installed = serde_json::Map::new();
    for title in titles {
        // Heroic's folder is not always named like the game.
        let install = games_folder.join(format!("{title} (install)"));
        write(&install.join("game.bin"), "x");
        installed.insert(
            format!("app_{}", title.replace(' ', "_")),
            serde_json::json!({ "title": title, "install_path": install }),
        );
    }
    write(
        &legendary.join("installed.json"),
        &serde_json::Value::Object(installed).to_string(),
    );
    (games_folder, legendary)
}

fn epic_library(roots: Vec<PathBuf>) -> Vec<ProviderLibraryConfig> {
    vec![ProviderLibraryConfig {
        provider: Provider::EpicGames,
        library_paths: roots,
        enabled: true,
    }]
}

fn titles_of(games: &[GameEntry]) -> Vec<String> {
    let mut titles: Vec<String> = games.iter().map(|g| g.name.clone()).collect();
    titles.sort();
    titles
}

#[test]
fn an_epic_game_in_heroics_games_folder_is_listed_once_in_either_order() {
    let tmp = TempDir::new().unwrap();
    let (games_folder, legendary) = heroic_with_epic_games(&tmp, &["Alpha", "Beta"]);
    // A GOG game Heroic installed into the same folder is no Epic game.
    write(&games_folder.join("Gamma/game.bin"), "x");
    let host = host_in(&tmp);

    for roots in [
        vec![games_folder.clone(), legendary.clone()],
        vec![legendary, games_folder],
    ] {
        let games = scan_provider_libraries_on(&host, &epic_library(roots));

        assert_eq!(titles_of(&games), vec!["Alpha", "Beta"]);
        assert!(games.iter().all(|g| g.app_id.is_some()));
    }
}

#[test]
fn a_folder_with_no_launcher_record_is_still_listed_when_there_is_no_record_at_all() {
    let tmp = TempDir::new().unwrap();
    let host = host_in(&tmp);
    let games_folder = host.home.join("Games/Heroic");
    write(&games_folder.join("Alpha/game.bin"), "x");

    let games = scan_provider_libraries_on(&host, &epic_library(vec![games_folder]));

    assert_eq!(titles_of(&games), vec!["Alpha"]);
}

#[test]
fn a_gog_game_heroic_installed_is_not_also_listed_as_an_epic_folder() {
    let tmp = TempDir::new().unwrap();
    let host = host_in(&tmp);
    let games_folder = host.home.join("Games/Heroic");
    let install = games_folder.join("Witcher");
    write(&install.join("game.bin"), "x");
    let gog_store = host.config.join("heroic/gog_store");
    write(
        &gog_store.join("installed.json"),
        &serde_json::json!({
            "installed": [{ "appName": "1207658924", "title": "Witcher", "install_path": install }]
        })
        .to_string(),
    );
    let libraries = vec![
        ProviderLibraryConfig {
            provider: Provider::EpicGames,
            library_paths: vec![games_folder],
            enabled: true,
        },
        ProviderLibraryConfig {
            provider: Provider::Gog,
            library_paths: vec![gog_store],
            enabled: true,
        },
    ];

    let games = scan_provider_libraries_on(&host, &libraries);

    assert_eq!(
        games.len(),
        1,
        "{:?}",
        games.iter().map(|g| &g.id).collect::<Vec<_>>()
    );
    assert_eq!(games[0].provider, Provider::Gog);
}

#[test]
fn a_save_folder_inside_a_very_large_install_is_still_counted() {
    let tmp = TempDir::new().unwrap();
    let install = tmp.path().join("install");
    // The saves are made first; most file systems list the newest entries first.
    for slot in 1..=5 {
        write(&install.join(format!("data/slot{slot}.sav")), "progress");
    }
    for n in 0..25_000 {
        write(&install.join(format!("data/asset{n}.bin")), "");
    }

    let stats = measure_root(&install, &["data/*.sav".to_string()], &[]);

    assert_eq!(stats.files, 5);
    assert!(!stats.truncated);
}

#[test]
fn a_repository_folder_made_under_an_old_id_is_restored_into_the_installed_game() {
    let tmp = TempDir::new().unwrap();
    // This PC backed "Дота 2" up when its id was still just "2".
    let saves = tmp.path().join("old-pc/saves");
    write(&saves.join("slot.sav"), "from the other PC");
    let mut old_pc = config_in(&tmp);
    old_pc.provider_libraries.clear();
    old_pc.games.push(GameEntry {
        id: GameId::new("steam:2"),
        name: "Дота 2".to_string(),
        game_slug: "2".to_string(),
        provider: Provider::Steam,
        app_id: Some("570".to_string()),
        save_dir: saves,
        enabled: true,
        ..Default::default()
    });
    let backup = SyncOptions {
        remote: RemoteMode::LocalOnly,
        ..Default::default()
    };
    sync_games(&mut old_pc, &[GameId::new("steam:2")], backup).unwrap();

    // A fresh PC with the same repository and the game installed, with a manifest of its own.
    let libraries = steam_library_with(&tmp, &[("570", "Дота 2")]);
    let install = tmp.path().join("steam/steamapps/common/dir570");
    write(
        &install.join(".ludusavi.yaml"),
        "Дота 2:\n  files:\n    <base>/userdata:\n      tags: [save]\n",
    );
    write(&install.join("userdata/earlier.sav"), "started here");
    let mut fresh_pc = config_in(&tmp);
    fresh_pc.provider_libraries = libraries;

    reinstate_full_structure(
        &mut fresh_pc,
        None,
        &tmp.path().join("fallback"),
        RunningGames::Known(&Default::default()),
    )
    .unwrap();

    let restored = fs::read_to_string(install.join("userdata/slot.sav"));
    assert_eq!(restored.unwrap(), "from the other PC");
}
