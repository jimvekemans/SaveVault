//! The whole window, headless: frames drawn while the window changes size from one frame to
//! the next, as when it is maximized or its edge is dragged quickly.

use super::{GuiCaptureOptions, GuiLaunchOptions, SaveVaultApp, StartWindow};
use crate::context::{AppContext, HostDirs, ReadOnlyConfigStore, ResolvedAppPaths};
use crate::models::{GameEntry, Provider};
use eframe::egui;
use std::sync::Arc;

fn app_for(
    tmp: &tempfile::TempDir,
    view: &str,
    real_config: Option<std::path::PathBuf>,
) -> (egui::Context, SaveVaultApp) {
    let config_path = real_config.unwrap_or_else(|| {
        let path = tmp.path().join("config.json");
        let mut config = crate::config::default_config();
        config.onboarding_done = true;
        config.mouse_keyboard_controls = crate::models::MouseKeyboardControls::On;
        config.ignored_game_ids = vec![
            "steam:the_witcher_3_wild_hunt_complete_edition_with_a_long_name".into(),
            "gog:cyberpunk_2077".into(),
        ];
        config.auto_update_detection_db = false;
        config.local_repo_path = tmp.path().join("repo");
        config.games = (0..12)
            .map(|i| GameEntry {
                id: format!("steam:game_{i}").as_str().into(),
                name: format!("A game with a rather long name, number {i}"),
                game_slug: format!("game_{i}"),
                provider: Provider::Steam,
                save_dir: tmp.path().join(format!("saves/{i}")),
                ..Default::default()
            })
            .collect();
        crate::config::save_config(&path, &config).unwrap();
        path
    });
    let mut resolved =
        ResolvedAppPaths::resolve_from_env().with_config_override(config_path);
    resolved.paths.data_dir = tmp.path().join("data");
    resolved.paths.log_dir = tmp.path().join("data/logs");
    resolved.paths.db_dir = tmp.path().join("data/detection");
    // A plugin list that cannot be fetched, so pages show what they say when it is missing,
    // without the network.
    let plugins = crate::plugins::Plugins::new(tmp.path().join("plugins"))
        .trusting(crate::plugins::index::testing::TestSigner::new().key())
        .index_from(format!(
            "file://{}",
            tmp.path().join("no-plugins.json").display()
        ));
    let ctx = AppContext::builder()
        .paths(resolved)
        .config_store(Arc::new(ReadOnlyConfigStore))
        .host_dirs(HostDirs::under(tmp.path()))
        .plugins(plugins)
        .build()
        .unwrap();
    let egui_ctx = egui::Context::default();
    let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
    let launch = GuiLaunchOptions {
        initial_window_size: None,
        capture: Some(GuiCaptureOptions {
            output_path: tmp.path().join("unused.ppm"),
            theme_override: None,
            onboarding_preview: false,
            selected_game: None,
            initial_view: Some(view.to_string()),
        }),
    };
    let app = SaveVaultApp::new(&cc, ctx, StartWindow::Normal, launch);
    (egui_ctx, app)
}

/// Draws one frame and returns what was painted past the window's right edge: content that is
/// cut off. Content a scroll area hides on purpose is clipped inside the window, so it is not
/// counted.
fn frame_at(
    ctx: &egui::Context,
    app: &mut SaveVaultApp,
    width: f32,
    height: f32,
) -> Vec<String> {
    use eframe::App;
    let mut frame = eframe::Frame::_new_kittest();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, height),
        )),
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        app.logic(ui.ctx(), &mut frame);
        app.ui(ui, &mut frame);
    });
    out.textures_delta.clear();
    let mut cut = Vec::new();
    for clipped in &out.shapes {
        // Content is cut where it runs past what it is clipped to: the window, or the page's
        // scroll area, whose edge is the page margin away from the window's. Narrower clips
        // (a sideways strip of tabs inside a card) hide content on purpose.
        let edge = clipped.clip_rect.right().min(width);
        if edge < width - PAGE_EDGE {
            continue;
        }
        collect_cut(&clipped.shape, edge, &mut cut);
    }
    cut
}

/// How far from the window's edge a page's own scroll area may end.
const PAGE_EDGE: f32 = 40.0;

/// The parts of `shape` (groups opened) painted past `edge`. A card's soft shadow and a scroll
/// area's fade may reach past it; they are not content.
fn collect_cut(shape: &egui::epaint::Shape, edge: f32, cut: &mut Vec<String>) {
    match shape {
        egui::epaint::Shape::Vec(parts) => {
            for part in parts {
                collect_cut(part, edge, cut);
            }
        }
        egui::epaint::Shape::Rect(rect) if rect.blur_width > 0.0 => {}
        egui::epaint::Shape::Mesh(_) => {}
        _ => {
            let bounds = shape.visual_bounding_rect();
            if bounds.is_finite() && bounds.right() > edge + 1.0 && bounds.left() < edge
            {
                cut.push(describe(shape, bounds));
            }
        }
    }
}

fn describe(shape: &egui::epaint::Shape, bounds: egui::Rect) -> String {
    match shape {
        egui::epaint::Shape::Text(text) => {
            format!("text {:?} at {bounds:?}", text.galley.text())
        }
        _ => format!("a shape at {bounds:?}"),
    }
}

const WIDTHS: [f32; 14] = [
    1220.0, 3840.0, 560.0, 5120.0, 759.0, 761.0, 760.0, 2560.0, 600.0, 7680.0, 900.0,
    1919.0, 560.0, 3840.0,
];

#[test]
fn every_page_survives_the_window_changing_size_on_every_frame() {
    for view in [
        "games",
        "games:timeline",
        "games:folders",
        "games:profiles",
        "games:more",
        "import",
        "editor",
        "logs",
        "settings",
        "settings:cloud",
        "settings:plugins",
    ] {
        let tmp = tempfile::TempDir::new().unwrap();
        let (ctx, mut app) = app_for(&tmp, view, None);
        for (at, width) in WIDTHS.iter().cycle().take(60).enumerate() {
            let height = if at % 3 == 0 { 2160.0 } else { 700.0 };
            let _ = frame_at(&ctx, &mut app, *width, height);
        }
    }
}

/// The same with the settings of the person running the tests (read-only), when asked for:
/// `SAVEVAULT_TEST_REAL_CONFIG=1 cargo test --lib window_tests -- --ignored`.
#[test]
#[ignore = "uses this PC's own settings"]
fn every_page_with_this_pcs_settings_survives_fast_resizing() {
    let config = crate::config::default_config_path();
    for view in [
        "games",
        "games:timeline",
        "editor",
        "settings",
        "import",
        "logs",
    ] {
        let tmp = tempfile::TempDir::new().unwrap();
        let (ctx, mut app) = app_for(&tmp, view, Some(config.clone()));
        for (at, width) in WIDTHS.iter().cycle().take(60).enumerate() {
            let height = if at % 3 == 0 { 2160.0 } else { 700.0 };
            let _ = frame_at(&ctx, &mut app, *width, height);
        }
    }
}

#[test]
fn a_panic_is_written_to_the_log_with_where_it_happened() {
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("savevault.log");
    super::log_panics_to(log.clone());

    let outcome = std::thread::Builder::new()
        .name("crash-test".into())
        .spawn(|| panic!("the window is too wide"))
        .unwrap()
        .join();
    // Back to the standard hook for the other tests in this process.
    let _ = std::panic::take_hook();

    assert!(outcome.is_err());
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("[ERROR] [crash] Panic in thread 'crash-test'"),
        "{text}"
    );
    assert!(text.contains("the window is too wide"), "{text}");
    assert!(
        text.contains("window_tests.rs"),
        "the place of the panic: {text}"
    );
}

#[test]
fn no_page_is_cut_off_at_the_right_edge_of_a_narrow_window() {
    let mut problems = Vec::new();
    for view in [
        "games",
        "games:timeline",
        "games:folders",
        "games:profiles",
        "games:more",
        "import",
        "editor",
        "logs",
        "settings",
        "settings:cloud",
        "settings:stores",
        "settings:protection",
        "settings:retroarch",
        "settings:plugins",
    ] {
        for width in [560.0_f32, 640.0, 760.0, 900.0, 1220.0] {
            let tmp = tempfile::TempDir::new().unwrap();
            let (ctx, mut app) = app_for(&tmp, view, None);
            app.scan_banner = Some(
                "3 games have a more precise save location · 2 installed games are not \
                 protected yet"
                    .to_string(),
            );
            app.untracked = (0..2)
                .map(|i| GameEntry {
                    id: format!("steam:new_{i}").as_str().into(),
                    name: format!("S.T.A.L.K.E.R. 2: Heart of Chornobyl, edition {i}"),
                    game_slug: format!("new_{i}"),
                    provider: Provider::Steam,
                    ..Default::default()
                })
                .collect();
            app.push_log(
                crate::models::LogLevel::Warning,
                "job",
                "Loading save location database was not started: another SaveVault window or \
                 command is busy with the saves. Try again in a moment.",
            );
            // The plugin list is looked for once Settings > Plugins has been open.
            if view == "settings:retroarch" {
                app.apply_capture_view("settings:plugins");
                for _ in 0..3 {
                    let _ = frame_at(&ctx, &mut app, width, 800.0);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                app.apply_capture_view(view);
            }
            let mut cut = Vec::new();
            for _ in 0..4 {
                cut = frame_at(&ctx, &mut app, width, 800.0);
            }
            if !cut.is_empty() {
                cut.truncate(6);
                cut.dedup();
                problems.push(format!("{view} at {width}: {}", cut.join("; ")));
            }
        }
    }
    assert!(problems.is_empty(), "cut off:\n{}", problems.join("\n"));
}
