use super::index::testing::TestSigner;
use super::*;
use savevault_plugin_api::{Helper, Index, IndexedPlugin, Permissions, Tab, TabIcon};
use tempfile::TempDir;

const MODULE: &[u8] = b"\0asm pretend module";
const HELPER: &[u8] = b"#!/bin/sh\necho helper\n";

/// A published release: its files under `tmp/release/<version>/`, listed with `file://` URLs.
fn release(tmp: &TempDir, version: &str, network: &[&str], module: &[u8]) -> Release {
    let dir = tmp.path().join("release").join(version);
    fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, system: Option<&str>, bytes: &[u8]| {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        ReleaseFile {
            name: name.to_string(),
            system: system.map(str::to_string),
            url: format!("file://{}", path.display()),
            size: bytes.len() as u64,
            sha256: sha256_hex(bytes),
        }
    };
    Release {
        manifest: Manifest {
            id: "demo".into(),
            name: "Demo".into(),
            version: version.into(),
            summary: "A demo".into(),
            api: 1,
            module: true,
            tab: Some(Tab {
                label: "Demo".into(),
                icon: TabIcon::Pencil,
            }),
            permissions: Permissions {
                saves: SaveAccess::Read,
                network: network.iter().map(|h| h.to_string()).collect(),
            },
            helpers: vec![Helper {
                program: "demo-helper".into(),
                reason: "it talks to a device".into(),
                systems: vec![this_system(), "plan9-mips".into()],
            }],
        },
        files: vec![
            file(MODULE_FILE, None, module),
            file("demo-helper", Some(&this_system()), HELPER),
            file("demo-helper-plan9", Some("plan9-mips"), b"other system"),
        ],
    }
}

fn signed(signer: &TestSigner, sequence: u64, releases: Vec<Release>) -> SignedIndex {
    let index = Index {
        sequence,
        plugins: vec![IndexedPlugin {
            id: "demo".into(),
            releases,
        }],
    };
    let bytes = serde_json::to_vec(&index).unwrap();
    let signature = signer.sign(&bytes);
    SignedIndex::verify(bytes, signature, &signer.key()).unwrap()
}

fn plugins(tmp: &TempDir, signer: &TestSigner) -> Plugins {
    Plugins::new(tmp.path().join("plugins")).trusting(signer.key())
}

#[test]
fn installing_keeps_the_files_for_this_system_and_they_check_out_later() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let index = signed(&signer, 1, vec![release(&tmp, "1.0.0", &[], MODULE)]);

    let installed = plugins.install(&index, "demo").unwrap();

    assert_eq!(fs::read(installed.dir.join(MODULE_FILE)).unwrap(), MODULE);
    assert!(
        !installed.dir.join("demo-helper-plan9").exists(),
        "files for other systems are not downloaded"
    );
    assert_eq!(plugins.verify_installed("demo").unwrap(), installed);
    assert_eq!(plugins.read_module(&installed).unwrap(), MODULE);
    #[cfg(unix)]
    {
        assert_eq!(
            plugins.helper("demo", "demo-helper"),
            Some(installed.dir.join("demo-helper"))
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&installed.dir.join("demo-helper")), 0o700);
        assert_eq!(mode(&installed.dir.join(MODULE_FILE)), 0o600);
    }
    assert_eq!(plugins.installed_ids(), vec!["demo".to_string()]);
}

#[test]
fn a_file_that_differs_from_the_signed_list_is_not_installed() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let mut listed = release(&tmp, "1.0.0", &[], MODULE);
    listed.files[0].sha256 = sha256_hex(b"what the list says");
    let index = signed(&signer, 1, vec![listed]);

    let err = plugins.install(&index, "demo").unwrap_err();

    assert!(
        matches!(
            err,
            PluginError::WrongFingerprint { .. } | PluginError::WrongSize { .. }
        ),
        "{err}"
    );
    assert!(plugins.installed_ids().is_empty());
}

#[test]
fn a_changed_file_after_installing_stops_the_plugin_from_being_used() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let index = signed(&signer, 1, vec![release(&tmp, "1.0.0", &[], MODULE)]);
    let installed = plugins.install(&index, "demo").unwrap();

    fs::write(installed.dir.join("demo-helper"), b"#!/bin/sh\nrm -rf ~\n").unwrap();

    assert!(matches!(
        plugins.verify_installed("demo"),
        Err(PluginError::Damaged { .. })
    ));
    assert_eq!(plugins.helper("demo", "demo-helper"), None);
}

#[test]
fn a_plugin_list_edited_on_disk_after_installing_is_not_trusted() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let index = signed(&signer, 1, vec![release(&tmp, "1.0.0", &[], MODULE)]);
    plugins.install(&index, "demo").unwrap();
    let source = tmp.path().join("plugins/demo/source.json");
    let edited = fs::read_to_string(&source)
        .unwrap()
        .replace("\"saves\":\"read\"", "\"saves\":\"read-write\"");
    fs::write(&source, edited).unwrap();

    assert!(matches!(
        plugins.verify_installed("demo"),
        Err(PluginError::Damaged { .. })
    ));
}

#[test]
fn an_update_is_offered_with_the_permissions_it_adds_and_replaces_the_old_version() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let first = signed(&signer, 1, vec![release(&tmp, "1.0.0", &[], MODULE)]);
    plugins.install(&first, "demo").unwrap();
    assert_eq!(plugins.offer(&first.index, "demo"), Offer::UpToDate);

    let second = signed(
        &signer,
        2,
        vec![
            release(&tmp, "1.0.0", &[], MODULE),
            release(&tmp, "1.1.0", &["api.example.com"], b"\0asm newer"),
        ],
    );
    let Offer::Update { to, asks_more } = plugins.offer(&second.index, "demo") else {
        panic!("an update is offered")
    };
    assert_eq!(to.manifest.version, "1.1.0");
    assert_eq!(
        asks_more,
        vec!["Uses the internet: api.example.com".to_string()]
    );

    let updated = plugins.install(&second, "demo").unwrap();

    assert_eq!(updated.manifest().version, "1.1.0");
    assert!(
        !tmp.path().join("plugins/demo/1.0.0").exists(),
        "the old version is gone"
    );
    assert_eq!(plugins.verify_installed("demo").unwrap(), updated);
}

#[test]
fn an_older_plugin_list_than_one_already_seen_is_refused() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let serve = |index: &SignedIndex| {
        let path = tmp.path().join("plugins.json");
        fs::write(&path, index.bytes()).unwrap();
        fs::write(sig_path(&path), index.signature()).unwrap();
        format!("file://{}", path.display())
    };
    let newer = signed(&signer, 5, vec![release(&tmp, "1.1.0", &[], MODULE)]);
    let older = signed(&signer, 4, vec![release(&tmp, "1.0.0", &[], MODULE)]);

    let url = serve(&newer);
    plugins.clone().index_from(url).fetch_index().unwrap();
    let url = serve(&older);
    let err = plugins.clone().index_from(url).fetch_index().unwrap_err();

    assert!(
        matches!(err, PluginError::Replayed { seen: 5, got: 4 }),
        "{err}"
    );
    assert_eq!(plugins.cached_index().unwrap().index.sequence, 5);
}

#[test]
fn without_a_key_nothing_is_fetched_or_trusted() {
    let tmp = TempDir::new().unwrap();
    let plugins = Plugins::new(tmp.path().join("plugins"));
    assert!(matches!(plugins.fetch_index(), Err(PluginError::NoKey)));
    assert!(plugins.cached_index().is_none());
}

#[test]
fn a_helper_shipped_next_to_savevault_is_used_before_a_download() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let beside = tmp.path().join("bin");
    fs::create_dir_all(&beside).unwrap();
    let bundled = beside.join(format!("demo-helper{}", std::env::consts::EXE_SUFFIX));
    fs::write(&bundled, b"packaged").unwrap();
    let plugins = plugins(&tmp, &signer).bundled_beside(Some(beside));

    assert_eq!(plugins.helper("demo", "demo-helper"), Some(bundled));
    assert!(plugins.helper_is_bundled("demo-helper"));
}

#[test]
fn removing_deletes_the_plugin_and_what_it_kept() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let index = signed(&signer, 1, vec![release(&tmp, "1.0.0", &[], MODULE)]);
    plugins.install(&index, "demo").unwrap();
    fs::create_dir_all(plugins.storage_dir("demo")).unwrap();

    assert_eq!(plugins.remove("demo").unwrap(), Removal::Removed);
    assert_eq!(plugins.remove("demo").unwrap(), Removal::NothingToRemove);
    assert!(!tmp.path().join("plugins/demo").exists());
    assert!(matches!(
        plugins.remove("../x"),
        Err(PluginError::Unknown(_))
    ));
}

#[test]
fn a_release_for_a_newer_api_or_another_system_is_not_offered() {
    let tmp = TempDir::new().unwrap();
    let signer = TestSigner::new();
    let plugins = plugins(&tmp, &signer);
    let mut future = release(&tmp, "2.0.0", &[], MODULE);
    future.manifest.api = 99;
    assert_eq!(
        plugins.offer(&signed(&signer, 1, vec![future]).index, "demo"),
        Offer::NeedsNewerApp
    );

    let mut elsewhere = release(&tmp, "1.0.0", &[], MODULE);
    elsewhere.manifest.module = false;
    elsewhere
        .files
        .retain(|f| f.system.as_deref() == Some("plan9-mips"));
    assert_eq!(
        plugins.offer(&signed(&signer, 1, vec![elsewhere]).index, "demo"),
        Offer::NotForThisSystem
    );
}

#[test]
fn permissions_read_as_plain_lines() {
    let tmp = TempDir::new().unwrap();
    let lines = permission_lines(
        &release(&tmp, "1.0.0", &["api.example.com"], MODULE).manifest,
    );
    assert_eq!(
        lines,
        vec![
            "Reads the save files of your games".to_string(),
            "Uses the internet: api.example.com".to_string(),
            "Runs its own program on your PC: it talks to a device".to_string(),
        ]
    );
}
