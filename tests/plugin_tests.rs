//! The example plugin (`plugins/save-notes`), built to WebAssembly, run through SaveVault's
//! sandbox and host: the whole contract of `docs/PLUGINS.md` end to end.
//!
//! Needs the module: `cargo build -p save-notes --target wasm32-unknown-unknown --release`
//! (CI does this first). Without it the test says so and passes, so a plain `cargo test` works.

use save_game_manager::models::{GameEntry, Provider};
use save_game_manager::plugins::host::{AppHost, HostView};
use save_game_manager::plugins::runtime::Module;
use savevault_plugin_api::{Interaction, Manifest, Node, RenderInput};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

fn built_module() -> Option<Vec<u8>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/wasm32-unknown-unknown/release/save_notes.wasm");
    match std::fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(_) => {
            eprintln!("skipped: {} is not built", path.display());
            None
        }
    }
}

fn texts(node: &Node, out: &mut Vec<String>) {
    match node {
        Node::Text { text, .. } | Node::Mono { text } | Node::Heading { text } => {
            out.push(text.clone())
        }
        Node::Column { children }
        | Node::Card { children }
        | Node::Subcard { children }
        | Node::Row { children }
        | Node::Notice { children, .. } => children.iter().for_each(|c| texts(c, out)),
        Node::Columns { columns } => {
            columns.iter().flatten().for_each(|c| texts(c, out))
        }
        _ => {}
    }
}

#[test]
fn the_example_plugin_draws_a_games_saves_and_keeps_a_note() {
    let Some(wasm) = built_module() else { return };
    let tmp = tempfile::TempDir::new().unwrap();
    let saves = tmp.path().join("saves");
    std::fs::create_dir_all(&saves).unwrap();
    std::fs::write(saves.join("ER0000.sl2"), b"souls").unwrap();
    let mut config = save_game_manager::config::default_config();
    config.local_repo_path = tmp.path().join("repo");
    config.games = vec![GameEntry {
        id: "steam:elden_ring".into(),
        name: "ELDEN RING".into(),
        game_slug: "elden_ring".into(),
        provider: Provider::Steam,
        save_dir: saves,
        ..Default::default()
    }];
    let manifest: Manifest =
        serde_json::from_str(include_str!("../plugins/save-notes/plugin.json"))
            .unwrap();
    let view = Arc::new(Mutex::new(HostView {
        config: Arc::new(config),
        selected: Some("steam:elden_ring".into()),
        running: Default::default(),
    }));
    let (tx, _rx) = mpsc::channel();
    let storage = tmp.path().join("storage");
    let host = AppHost::new(&manifest, storage.clone(), view, tx);
    let mut module = Module::load(&wasm, Box::new(host)).unwrap();
    let frame = |module: &mut Module, interactions: Vec<Interaction>| {
        module
            .render(&RenderInput {
                width: 700.0,
                dark: false,
                interactions,
            })
            .unwrap()
    };

    let first = frame(&mut module, Vec::new());
    frame(
        &mut module,
        vec![Interaction::Text {
            key: "note".into(),
            value: "Before Margit".into(),
        }],
    );
    frame(
        &mut module,
        vec![Interaction::Clicked { key: "save".into() }],
    );

    let mut shown = Vec::new();
    texts(&first, &mut shown);
    assert!(shown.iter().any(|t| t == "ER0000.sl2"), "{shown:?}");
    let kept = std::fs::read_to_string(storage.join("storage.json")).unwrap();
    assert!(kept.contains("Before Margit"), "{kept}");
}
