//! Plugins in the window (`docs/PLUGINS.md`): loading the installed ones, their sidebar tabs,
//! the signed index and its checks, and installing, updating and removing in the background.

use super::{AppTab, SaveVaultApp};
use crate::models::LogLevel;
use crate::plugins::host::{AppHost, HostMessage, HostView};
use crate::plugins::index::SignedIndex;
use crate::plugins::runtime::Module;
use crate::plugins::{
    InstalledPlugin, MOUSE_LOOK, MOUSE_LOOK_PROGRAM, Offer, Origin, PluginError,
    Removal, permission_lines,
};
use crate::sync_engine::human_bytes;
use crate::ui::{
    ActionButton, Badge, ButtonState, JizihubPalette, Spacing, VectorIcon,
};
use eframe::egui;
use savevault_plugin_api::{Event, Interaction, Manifest, RenderInput, TabIcon};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How often installed plugins are looked up in the index without being asked.
const DAILY: Duration = Duration::from_secs(24 * 60 * 60);
/// How soon opening Settings › Plugins fetches the index again.
const ON_OPEN: Duration = Duration::from_secs(10 * 60);

/// One installed plugin, as loaded at startup or after an install.
pub(super) struct LoadedPlugin {
    pub id: String,
    /// `None` when its files do not check out (see `problem`).
    pub manifest: Option<Manifest>,
    pub origin: Origin,
    module: Option<Module>,
    pub problem: Option<String>,
    /// What the player did with the tab on the last frame.
    pending: Vec<Interaction>,
}

impl LoadedPlugin {
    pub fn tab(&self) -> Option<(&str, TabIcon)> {
        let manifest = self.manifest.as_ref()?;
        let tab = manifest.tab.as_ref()?;
        manifest.module.then_some((tab.label.as_str(), tab.icon))
    }
}

/// Install, update or remove of one plugin, running in the background.
struct PluginJob {
    id: String,
    rx: Receiver<Result<InstalledPlugin, PluginError>>,
}

/// Everything the window knows about plugins.
pub(super) struct PluginsState {
    pub loaded: Vec<LoadedPlugin>,
    index: Option<SignedIndex>,
    index_problem: Option<PluginError>,
    fetch: Option<Receiver<Result<SignedIndex, PluginError>>>,
    last_fetch: Option<Instant>,
    /// Install this plugin as soon as the index arrives.
    install_after_fetch: Option<String>,
    job: Option<PluginJob>,
    view: Arc<Mutex<HostView>>,
    outbox: Sender<HostMessage>,
    inbox: Receiver<HostMessage>,
    /// The mouse-look helper, checked once until a plugin changes.
    mouse_look: Option<Option<PathBuf>>,
    /// The plugin whose Uninstall was clicked, until the player confirms or cancels.
    confirm_uninstall: Option<String>,
}

impl Default for PluginsState {
    fn default() -> Self {
        let (outbox, inbox) = mpsc::channel();
        Self {
            loaded: Vec::new(),
            index: None,
            index_problem: None,
            fetch: None,
            last_fetch: None,
            install_after_fetch: None,
            job: None,
            view: Arc::default(),
            outbox,
            inbox,
            mouse_look: None,
            confirm_uninstall: None,
        }
    }
}

pub(super) fn tab_icon(icon: TabIcon) -> VectorIcon {
    match icon {
        TabIcon::Gamepad => VectorIcon::Gamepad,
        TabIcon::Pencil => VectorIcon::Pencil,
        TabIcon::Restore => VectorIcon::Restore,
        TabIcon::Activity => VectorIcon::Activity,
        TabIcon::Cloud => VectorIcon::Cloud,
        TabIcon::Search => VectorIcon::Search,
        TabIcon::Gear => VectorIcon::Gear,
    }
}

/// How much of a plugin the offer shows: everything on its card in Settings, or only what the
/// feature in front of the player needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OfferLook {
    Card,
    Inline,
}

impl SaveVaultApp {
    // -- loading -------------------------------------------------------------------------

    /// Loads every installed plugin that checks out, and the development plugin. Called once
    /// at startup.
    pub(super) fn load_plugins(&mut self) {
        self.plugins.index = self.ctx.plugins().cached_index();
        let ids = self.ctx.plugins().installed_ids();
        for id in ids {
            let loaded = self.load_plugin(&id);
            self.plugins.loaded.push(loaded);
        }
        if let Some(dev) = self.ctx.plugins().development() {
            let loaded = match dev {
                Ok(plugin) => self.start_plugin(plugin),
                Err(err) => LoadedPlugin {
                    id: "development".to_string(),
                    manifest: None,
                    origin: Origin::Development,
                    module: None,
                    problem: Some(err.to_string()),
                    pending: Vec::new(),
                },
            };
            self.plugins.loaded.push(loaded);
        }
    }

    fn load_plugin(&mut self, id: &str) -> LoadedPlugin {
        match self.ctx.plugins().verify_installed(id) {
            Ok(plugin) => self.start_plugin(plugin),
            Err(err) => LoadedPlugin {
                id: id.to_string(),
                manifest: None,
                origin: Origin::Signed,
                module: None,
                problem: Some(err.to_string()),
                pending: Vec::new(),
            },
        }
    }

    fn start_plugin(&mut self, plugin: InstalledPlugin) -> LoadedPlugin {
        let manifest = plugin.manifest().clone();
        let mut loaded = LoadedPlugin {
            id: manifest.id.clone(),
            manifest: Some(manifest.clone()),
            origin: plugin.origin,
            module: None,
            problem: None,
            pending: Vec::new(),
        };
        if !manifest.module {
            return loaded;
        }
        let host = AppHost::new(
            &manifest,
            self.ctx.plugins().storage_dir(&manifest.id),
            self.plugins.view.clone(),
            self.plugins.outbox.clone(),
        );
        match self
            .ctx
            .plugins()
            .read_module(&plugin)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                Module::load(&bytes, Box::new(host)).map_err(|e| e.to_string())
            }) {
            Ok(module) => loaded.module = Some(module),
            Err(err) => loaded.problem = Some(err),
        }
        loaded
    }

    fn reload_plugin(&mut self, id: &str) {
        let fresh = self.load_plugin(id);
        match self.plugins.loaded.iter_mut().find(|p| p.id == id) {
            Some(slot) => *slot = fresh,
            None => self.plugins.loaded.push(fresh),
        }
        self.plugins.mouse_look = None;
    }

    fn unload_plugin(&mut self, id: &str) {
        let at = self.plugins.loaded.iter().position(|p| p.id == id);
        if let Some(at) = at {
            self.plugins.loaded.remove(at);
            if let AppTab::Plugin(slot) = self.active_tab {
                if usize::from(slot) == at {
                    self.active_tab = AppTab::Settings;
                } else if usize::from(slot) > at {
                    self.active_tab = AppTab::Plugin(slot - 1);
                }
            }
        }
        self.plugins.mouse_look = None;
    }

    // -- talking to modules ----------------------------------------------------------------

    fn refresh_plugin_view(&mut self) {
        let mut view = self.plugins.view.lock().unwrap_or_else(|p| p.into_inner());
        view.config = Arc::new(self.config.clone());
        view.selected = self.selected_game_id.clone();
        view.running = self.running.clone();
    }

    /// Tells every running module about `event`.
    pub(super) fn tell_plugins(&mut self, event: Event) {
        if !self.plugins.loaded.iter().any(|p| p.module.is_some()) {
            return;
        }
        self.refresh_plugin_view();
        for plugin in &mut self.plugins.loaded {
            if let Some(module) = plugin.module.as_mut()
                && let Err(err) = module.event(&event)
            {
                plugin.problem = Some(err.to_string());
                plugin.module = None;
            }
        }
    }

    /// Log lines and finished requests from plugins, and the background jobs.
    pub(super) fn poll_plugins(&mut self) {
        while let Ok(message) = self.plugins.inbox.try_recv() {
            match message {
                HostMessage::Log { plugin, text } => {
                    self.push_log(
                        LogLevel::Info,
                        "plugin",
                        format!("{plugin}: {text}"),
                    );
                }
                HostMessage::Deliver { plugin, event } => {
                    if let Some(loaded) =
                        self.plugins.loaded.iter_mut().find(|p| p.id == plugin)
                        && let Some(module) = loaded.module.as_mut()
                        && let Err(err) = module.event(&event)
                    {
                        loaded.problem = Some(err.to_string());
                        loaded.module = None;
                    }
                    self.egui_ctx.request_repaint();
                }
            }
        }
        self.poll_index_fetch();
        self.poll_plugin_job();
        self.check_plugins_daily();
    }

    /// Draws plugin `slot`'s tab.
    pub(super) fn render_plugin_tab(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        slot: u16,
    ) {
        let at = usize::from(slot);
        if at >= self.plugins.loaded.len() {
            self.active_tab = AppTab::Settings;
            return;
        }
        if self.render_plugin_header(ui, pal, at) {
            self.settings_section = super::SettingsSection::Plugins;
            self.open_page(AppTab::Settings);
            return;
        }
        ui.gap(crate::ui::Gap::Item);
        self.refresh_plugin_view();
        // Like every page: as wide as is comfortable to read, scrolling when it is long.
        let width = ui
            .available_width()
            .min(crate::ui::ReadableWidth::Page.points());
        let input = RenderInput {
            width,
            dark: pal.mode == crate::models::ThemeMode::Dark,
            interactions: std::mem::take(&mut self.plugins.loaded[at].pending),
        };
        let plugin = &mut self.plugins.loaded[at];
        let name = plugin
            .manifest
            .as_ref()
            .map(|m| m.name.clone())
            .unwrap_or_else(|| plugin.id.clone());
        let tree = match plugin.module.as_mut().map(|m| m.render(&input)) {
            Some(Ok(tree)) => Some(tree),
            Some(Err(err)) => {
                plugin.problem = Some(err.to_string());
                plugin.module = None;
                None
            }
            None => None,
        };
        let Some(tree) = tree else {
            let problem = plugin.problem.clone().unwrap_or_default();
            let mut restart = false;
            crate::ui::notice_frame(pal, crate::ui::Spacing::density(ui), pal.warn_fg)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(format!("{name} stopped. {problem}"))
                            .color(pal.text_1),
                    );
                    restart = ActionButton::secondary("Start it again")
                        .show(ui, pal)
                        .clicked();
                });
            if restart {
                let id = self.plugins.loaded[at].id.clone();
                self.reload_plugin(&id);
            }
            return;
        };
        let id = self.plugins.loaded[at].id.clone();
        let height = ui.available_height();
        let interactions = crate::ui::VerticalScroll::new(("plugin_tab", id.as_str()))
            .max_height(Some(height))
            .show(ui, |ui| {
                ui.set_max_width(width);
                super::plugin_view::draw_tree(ui, pal, &id, &tree)
            });
        if !interactions.is_empty() {
            ui.ctx().request_repaint();
        }
        self.plugins.loaded[at].pending = interactions;
    }

    /// The line above a plugin's tab that says it is a plugin, and the way to its settings.
    /// Returns whether the player asked for them.
    fn render_plugin_header(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        at: usize,
    ) -> bool {
        let plugin = &self.plugins.loaded[at];
        let what = match (&plugin.manifest, plugin.origin) {
            (Some(m), Origin::Development) => {
                format!("Plugin · {} {} (development)", m.name, m.version)
            }
            (Some(m), Origin::Signed) => format!("Plugin · {} {}", m.name, m.version),
            (None, _) => format!("Plugin · {}", plugin.id),
        };
        egui::Sides::new()
            .height(crate::ui::CONTROL_HEIGHT)
            .show(
                ui,
                |ui| {
                    let size = egui::Vec2::splat(crate::ui::IconSize::Inline.points());
                    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                    VectorIcon::Plug.paint_in(ui.painter(), rect, pal.text_3);
                    ui.label(egui::RichText::new(what).small().color(pal.text_3));
                },
                |ui| {
                    ActionButton::ghost("Plugin settings")
                        .compact()
                        .show(ui, pal)
                        .clicked()
                },
            )
            .1
    }

    // -- the index -----------------------------------------------------------------------

    /// Fetches the index in the background unless one is on its way.
    pub(super) fn fetch_plugin_index(&mut self) {
        if self.plugins.fetch.is_some() || !self.ctx.plugins().has_key() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let plugins = self.ctx.plugins().clone();
        let wake = self.egui_ctx.clone();
        let started = std::thread::Builder::new()
            .name("savevault-plugin-index".into())
            .spawn(move || {
                if tx.send(plugins.fetch_index()).is_ok() {
                    wake.request_repaint();
                }
            });
        if started.is_ok() {
            self.plugins.fetch = Some(rx);
            self.plugins.last_fetch = Some(Instant::now());
        }
    }

    /// Opening Settings › Plugins looks again, at most every few minutes.
    pub(super) fn plugins_page_opened(&mut self) {
        let stale = self
            .plugins
            .last_fetch
            .is_none_or(|at| at.elapsed() > ON_OPEN);
        if stale {
            self.fetch_plugin_index();
        }
    }

    fn check_plugins_daily(&mut self) {
        if self.ctx.is_read_only()
            || self.plugins.fetch.is_some()
            || self
                .plugins
                .loaded
                .iter()
                .all(|p| p.origin == Origin::Development)
            || self
                .plugins
                .last_fetch
                .is_some_and(|at| at.elapsed() < DAILY)
        {
            return;
        }
        let checked_recently = self
            .ctx
            .plugins()
            .index_checked_at()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age < DAILY);
        if checked_recently {
            // Not again this run until a day has passed.
            self.plugins.last_fetch = Some(Instant::now());
        } else {
            self.fetch_plugin_index();
        }
    }

    fn poll_index_fetch(&mut self) {
        let Some(rx) = self.plugins.fetch.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(index)) => {
                self.plugins.index = Some(index);
                self.plugins.index_problem = None;
                if let Some(id) = self.plugins.install_after_fetch.take() {
                    self.start_plugin_install(&id);
                }
            }
            Ok(Err(err)) => {
                self.plugins.index_problem = Some(err.clone());
                if self.plugins.install_after_fetch.take().is_some() {
                    self.set_error_status(err.to_string());
                }
            }
            Err(mpsc::TryRecvError::Empty) => self.plugins.fetch = Some(rx),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// What the index offers for `id`, when there is an index.
    pub(super) fn plugin_offer(&self, id: &str) -> Option<Offer> {
        let index = self.plugins.index.as_ref()?;
        Some(self.ctx.plugins().offer(&index.index, id))
    }

    /// How many installed plugins have an update.
    pub(super) fn plugin_updates(&self) -> usize {
        self.plugins
            .loaded
            .iter()
            .filter(|p| matches!(self.plugin_offer(&p.id), Some(Offer::Update { .. })))
            .count()
    }

    // -- install, update, remove ---------------------------------------------------------

    /// Installs or updates `id` in the background, fetching the index first if there is none.
    pub(super) fn start_plugin_install(&mut self, id: &str) {
        if self.plugins.job.is_some() || self.ctx.is_read_only() {
            return;
        }
        let Some(index) = self.plugins.index.clone() else {
            self.plugins.install_after_fetch = Some(id.to_string());
            self.fetch_plugin_index();
            return;
        };
        let (tx, rx) = mpsc::channel();
        let plugins = self.ctx.plugins().clone();
        let wake = self.egui_ctx.clone();
        let job_id = id.to_string();
        let started = std::thread::Builder::new()
            .name("savevault-plugin-install".into())
            .spawn(move || {
                if tx.send(plugins.install(&index, &job_id)).is_ok() {
                    wake.request_repaint();
                }
            });
        if started.is_ok() {
            self.plugins.job = Some(PluginJob {
                id: id.to_string(),
                rx,
            });
        }
    }

    fn poll_plugin_job(&mut self) {
        let Some(job) = self.plugins.job.take() else {
            return;
        };
        match job.rx.try_recv() {
            Ok(outcome) => {
                // The module in use is the old one until it is loaded again.
                self.unload_plugin(&job.id);
                self.reload_plugin(&job.id);
                if job.id == MOUSE_LOOK {
                    self.bridge_setup = None;
                }
                match outcome {
                    Ok(plugin) => self.set_status(format!(
                        "{} {} is installed.",
                        plugin.manifest().name,
                        plugin.manifest().version
                    )),
                    Err(err) => self.set_error_status(err.to_string()),
                }
            }
            Err(mpsc::TryRecvError::Empty) => self.plugins.job = Some(job),
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// Removes plugin `id` and what it kept.
    pub(super) fn remove_plugin(&mut self, id: &str) -> Result<Removal, PluginError> {
        if self.ctx.is_read_only() {
            return Ok(Removal::NothingToRemove);
        }
        self.unload_plugin(id);
        let removal = self.ctx.plugins().remove(id);
        if id == MOUSE_LOOK {
            self.bridge_setup = None;
        }
        removal
    }

    fn is_busy_with(&self, id: &str) -> bool {
        self.plugins.job.as_ref().is_some_and(|j| j.id == id)
            || (self.plugins.fetch.is_some()
                && self.plugins.install_after_fetch.as_deref() == Some(id))
    }

    // -- mouse look ----------------------------------------------------------------------

    /// The mouse-look helper to start, checked again now, just before it would run.
    pub(super) fn mouse_look_helper(&mut self) -> Option<PathBuf> {
        let helper = self.ctx.plugins().helper(MOUSE_LOOK, MOUSE_LOOK_PROGRAM);
        self.plugins.mouse_look = Some(helper.clone());
        helper
    }

    /// The mouse-look helper as last checked, for drawing.
    pub(super) fn mouse_look_known(&mut self) -> Option<PathBuf> {
        if let Some(known) = &self.plugins.mouse_look {
            return known.clone();
        }
        self.mouse_look_helper()
    }

    // -- the offer -----------------------------------------------------------------------

    /// Where plugin `id` stands here, and the one button that moves it on.
    pub(super) fn render_plugin_offer(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        id: &str,
        look: OfferLook,
    ) {
        let small = |ui: &mut egui::Ui, text: String, color: egui::Color32| {
            ui.label(egui::RichText::new(text).small().color(color));
        };
        if self.is_busy_with(id) {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                small(ui, "Installing...".to_string(), pal.text_2);
            });
            return;
        }
        if id == MOUSE_LOOK && self.ctx.plugins().helper_is_bundled(MOUSE_LOOK_PROGRAM)
        {
            ui.horizontal_wrapped(|ui| {
                Badge::accent("Included").show(ui, pal);
                small(ui, "It came with SaveVault.".to_string(), pal.text_2);
            });
            return;
        }
        let loaded = self.plugins.loaded.iter().find(|p| p.id == id);
        let installed_version = loaded
            .and_then(|p| p.manifest.as_ref())
            .map(|m| m.version.clone());
        let damaged =
            loaded.and_then(|p| p.manifest.is_none().then(|| p.problem.clone()));
        let origin = loaded.map(|p| p.origin);
        let offer = self.plugin_offer(id);
        let mut install = false;
        let mut remove = false;
        let idle = self.plugins.job.is_none();

        if origin == Some(Origin::Development) {
            ui.horizontal_wrapped(|ui| {
                Badge::subtle("Development").show(ui, pal);
                small(
                    ui,
                    "Loaded unsigned from SAVEVAULT_PLUGIN_DEV.".to_string(),
                    pal.text_3,
                );
            });
            return;
        }
        if let Some(Some(problem)) = &damaged {
            small(ui, problem.clone(), pal.warn_fg);
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(version) = &installed_version {
                Badge::accent(&format!("Installed {version}")).show(ui, pal);
            }
            match &offer {
                Some(Offer::Install(release)) => {
                    let size: u64 = release.files.iter().map(|f| f.size).sum();
                    let label = if damaged.is_some() {
                        "Install again"
                    } else {
                        "Install"
                    };
                    install = ActionButton::secondary(&format!(
                        "{label} ({})",
                        human_bytes(size)
                    ))
                    .state(ButtonState::from(idle))
                    .show(ui, pal)
                    .clicked();
                }
                Some(Offer::Update { to, .. }) => {
                    install = ActionButton::secondary(&format!(
                        "Update to {}",
                        to.manifest.version
                    ))
                    .state(ButtonState::from(idle))
                    .show(ui, pal)
                    .clicked();
                }
                Some(Offer::UpToDate) if damaged.is_some() => {
                    install = ActionButton::secondary("Install again")
                        .state(ButtonState::from(idle))
                        .show(ui, pal)
                        .clicked();
                }
                Some(Offer::UpToDate) if installed_version.is_some() => {
                    small(ui, "Up to date.".to_string(), pal.text_3);
                }
                Some(Offer::UpToDate) => {}
                Some(Offer::NeedsNewerApp) => {
                    small(ui, "Needs a newer SaveVault.".to_string(), pal.text_3);
                }
                Some(Offer::NotForThisSystem) => {
                    small(ui, "Not available for this system.".to_string(), pal.text_3);
                }
                None if !self.ctx.plugins().has_key() => {
                    small(
                        ui,
                        "This build of SaveVault offers no plugins.".to_string(),
                        pal.text_3,
                    );
                }
                None if self.plugins.fetch.is_some() => {
                    ui.spinner();
                    small(ui, "Looking for plugins...".to_string(), pal.text_2);
                }
                None if matches!(
                    self.plugins.index_problem,
                    Some(PluginError::NoListYet)
                ) =>
                {
                    small(ui, PluginError::NoListYet.to_string(), pal.text_3);
                }
                None => {
                    install = ActionButton::secondary("Install")
                        .state(ButtonState::from(idle))
                        .show(ui, pal)
                        .clicked();
                }
            }
            // Also for a copy that does not check out: it can always be taken away.
            if look == OfferLook::Card && origin == Some(Origin::Signed) {
                remove = ActionButton::danger("Uninstall")
                    .compact()
                    .show(ui, pal)
                    .clicked();
            }
        });
        // A problem fetching the list gets a line of its own, so it wraps instead of squeezing
        // the button beside it.
        if offer.is_none()
            && let Some(problem) = &self.plugins.index_problem
            && !matches!(problem, PluginError::NoListYet)
        {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(problem.to_string())
                        .small()
                        .color(pal.warn_fg),
                )
                .wrap(),
            );
        }
        if let Some(Offer::Update { asks_more, .. }) = &offer
            && !asks_more.is_empty()
        {
            small(
                ui,
                format!("This update also asks to: {}", asks_more.join("; ")),
                pal.warn_fg,
            );
        }
        if install {
            self.start_plugin_install(id);
        }
        if remove {
            self.plugins.confirm_uninstall = Some(id.to_string());
        }
    }

    /// Asks before a plugin is uninstalled: its files and what it kept go.
    pub(super) fn render_uninstall_dialog(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
    ) {
        let Some(id) = self.plugins.confirm_uninstall.clone() else {
            return;
        };
        let name = self
            .plugin_manifest(&id)
            .map(|m| m.name)
            .unwrap_or_else(|| id.clone());
        let mut choice = None;
        let title = format!("Uninstall {name}?");
        let state = crate::ui::Dialog::new(&title).show(ctx, pal, |ui| {
            ui.label(
                egui::RichText::new(
                    "Its files are deleted from this PC, together with the settings it kept. Your saves and snapshots are not touched. You can install it again from this page.",
                )
                .color(pal.text_2),
            );
            if id == MOUSE_LOOK && self.config.mouse_keyboard_controls.is_on() {
                ui.gap(crate::ui::Gap::Tight);
                ui.label(
                    egui::RichText::new(
                        "Mouse & keyboard controls stay on, but mouse look stops until the plugin is installed again.",
                    )
                    .color(pal.warn_fg),
                );
            }
            ui.gap(crate::ui::Gap::Group);
            ui.horizontal(|ui| {
                if ActionButton::danger("Uninstall").show(ui, pal).clicked() {
                    choice = Some(true);
                }
                if ActionButton::secondary("Cancel").show(ui, pal).clicked() {
                    choice = Some(false);
                }
            });
        });
        if state.is_dismissed() {
            choice = Some(false);
        }
        match choice {
            Some(true) => {
                self.plugins.confirm_uninstall = None;
                match self.remove_plugin(&id) {
                    Ok(_) => self.set_status(format!("{name} was uninstalled.")),
                    Err(err) => self.set_error_status(err.to_string()),
                }
            }
            Some(false) => self.plugins.confirm_uninstall = None,
            None => {}
        }
    }

    /// The manifest to describe `id` with: the installed one, else the one on offer.
    pub(super) fn plugin_manifest(&self, id: &str) -> Option<Manifest> {
        if let Some(manifest) = self
            .plugins
            .loaded
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.manifest.clone())
        {
            return Some(manifest);
        }
        let index = self.plugins.index.as_ref()?;
        index
            .index
            .plugin(id)?
            .newest_for(savevault_plugin_api::SUPPORTED_APIS)
            .map(|r| r.manifest.clone())
    }

    /// Every plugin id worth a card: installed, in development, or on offer.
    pub(super) fn plugin_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> =
            self.plugins.loaded.iter().map(|p| p.id.clone()).collect();
        if let Some(index) = &self.plugins.index {
            for plugin in &index.index.plugins {
                if !ids.contains(&plugin.id) {
                    ids.push(plugin.id.clone());
                }
            }
        }
        ids
    }

    pub(super) fn plugin_index_problem(&self) -> Option<String> {
        self.plugins.index_problem.as_ref().map(ToString::to_string)
    }

    pub(super) fn plugin_index_checked_at(&self) -> Option<SystemTime> {
        self.ctx.plugins().index_checked_at()
    }

    /// The sidebar tab of the `nth` plugin that has one.
    pub(super) fn nth_plugin_tab(&self, nth: usize) -> Option<AppTab> {
        let at = self
            .plugins
            .loaded
            .iter()
            .enumerate()
            .filter(|(_, p)| p.tab().is_some())
            .nth(nth)?
            .0;
        u16::try_from(at).ok().map(AppTab::Plugin)
    }

    pub(super) fn plugin_index_fetching(&self) -> bool {
        self.plugins.fetch.is_some()
    }
}

/// The permission lines of `manifest`, for its card.
pub(super) fn describe_permissions(manifest: &Manifest) -> Vec<String> {
    let lines = permission_lines(manifest);
    if lines.is_empty() {
        vec!["Needs nothing beyond its own tab".to_string()]
    } else {
        lines
    }
}
