use super::*;

fn sign_in_field_frame(
    pal: &JizihubPalette,
    section_highlighted: bool,
    field_missing: bool,
) -> egui::Frame {
    if field_missing {
        egui::Frame::new()
            .fill(pal.accent_soft)
            .stroke(egui::Stroke::new(1.5, pal.warn_fg))
            .corner_radius(egui::CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(8, 6))
    } else if section_highlighted {
        egui::Frame::new()
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::new(1.0, egui::Color32::TRANSPARENT))
            .corner_radius(egui::CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(8, 6))
    } else {
        egui::Frame::NONE
    }
}

/// Renders a collapsible Settings section card whose header remains clickable to toggle
/// collapse/expansion. Setting `force_open` expands the section (e.g. when scrolled to).
#[allow(clippy::too_many_arguments)]
fn settings_section(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    frame: egui::Frame,
    id_salt: &str,
    title: &str,
    force_open: bool,
    header_extra: impl FnOnce(&mut egui::Ui),
    body: impl FnOnce(&mut egui::Ui),
) -> egui::InnerResponse<()> {
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        ui.make_persistent_id(id_salt),
        true,
    );
    if force_open {
        state.set_open(true);
    }
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            state.show_toggle_button(ui, egui::collapsing_header::paint_default_icon);
            let title_resp = ui
                .add(
                    egui::Button::new(
                        egui::RichText::new(title).strong().color(pal.text_1),
                    )
                    .frame(false),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if title_resp.clicked() {
                state.toggle(ui);
            }
            header_extra(ui);
        });
        state.show_body_unindented(ui, |ui| {
            ui.add_space(4.0);
            body(ui);
        });
    })
}

fn render_github_username_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    github_username: &mut String,
    section_highlighted: bool,
    missing_flag: bool,
    changed: &mut bool,
) {
    let username_missing = missing_flag && github_username.trim().is_empty();
    sign_in_field_frame(pal, section_highlighted, username_missing).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label("GitHub Username:");
            let reserve = if username_missing { 95.0 } else { 0.0 };
            if ui
                .add(
                    egui::TextEdit::singleline(github_username).desired_width(
                        (ui.available_width() - reserve)
                            .max(180.0)
                            .min(ui.available_width()),
                    ),
                )
                .changed()
            {
                *changed = true;
            }
            if username_missing {
                render_badge(ui, pal, "REQUIRED", BadgeStyle::Accent);
            }
        });
    });
}

impl SaveVaultApp {
    /// "Show SaveVault in the app menu": adds or removes the menu entry and icons (Linux).
    fn render_app_menu_switch(&mut self, ui: &mut egui::Ui) {
        let mut shown = crate::autostart::app_menu_entry() == MenuEntry::Present;
        let response = ui
            .checkbox(&mut shown, "Show SaveVault in the app menu")
            .on_hover_text("Adds a launcher with the SaveVault icon to your desktop's app menu. Off removes it again.");
        if !response.changed() {
            return;
        }
        let entry = if shown {
            MenuEntry::Present
        } else {
            MenuEntry::Absent
        };
        match crate::autostart::set_app_menu_entry(entry) {
            Ok(path) if shown => self.set_status(
                format!("Added SaveVault to the app menu ({}).", path.display()),
                false,
            ),
            Ok(_) => self.set_status("Removed SaveVault from the app menu.", false),
            Err(err) => self.set_status(
                format!("Could not change the app-menu entry: {err:#}"),
                true,
            ),
        }
    }

    /// One switch per game store. Off stops finding its games and pauses the tracked ones.
    pub(super) fn render_game_stores(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let platform = Platform::current();
        let provider_stats = self.gather_provider_stats();
        let (grand_tracked, grand_live, grand_vault, grand_has_vault) = provider_stats
            .values()
            .fold((0usize, 0u64, 0u64, false), |(t, l, v, has), s| {
                (
                    t + s.active_tracked,
                    l.saturating_add(s.live_bytes),
                    v.saturating_add(s.vault_bytes),
                    has || s.has_vault_stats,
                )
            });
        let grand_summary_text = format_grand_provider_summary(
            grand_tracked,
            grand_live,
            grand_vault,
            grand_has_vault,
        );
        let is_busy = self.busy;
        let mut find_clicked = false;
        let mut toggled: Option<(Provider, bool)> = None;
        let mut folders_changed = false;

        settings_section(
            ui,
            pal,
            glass_frame_1(pal),
            "settings_game_stores",
            "Game stores",
            false,
            |ui| {
                if outline_orange_button(ui, pal, !is_busy, "Find games now").clicked()
                {
                    find_clicked = true;
                }
                if let Some(summary) = &grand_summary_text {
                    ui.label(
                        egui::RichText::new(summary)
                            .monospace()
                            .small()
                            .color(pal.text_3),
                    );
                }
            },
            |ui| {
                ui.label(
                    egui::RichText::new(
                        "Turn a store off to stop looking for its games. Games already tracked from it are paused: \
                         kept, but not backed up automatically until you turn it back on.",
                    )
                    .color(pal.text_2),
                );
                ui.separator();
                egui::Grid::new("game_store_switches")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        for library in &mut self.config.provider_libraries {
                            let stats = provider_stats
                                .get(&library.provider)
                                .copied()
                                .unwrap_or_default();
                            if ui
                                .checkbox(
                                    &mut library.enabled,
                                    library.provider.display_name(),
                                )
                                .changed()
                            {
                                toggled = Some((library.provider, library.enabled));
                            }
                            let (prefix_part, size_part, folders_part) =
                                store_summary_parts(library, &stats, platform);
                            let small_font = egui::TextStyle::Small.resolve(ui.style());
                            let mono_small = egui::FontId::monospace(small_font.size);
                            let mut job = egui::text::LayoutJob::default();
                            let mut has_prev = false;
                            if let Some(p) = prefix_part {
                                job.append(
                                    &p,
                                    0.0,
                                    egui::TextFormat::simple(
                                        small_font.clone(),
                                        pal.text_3,
                                    ),
                                );
                                has_prev = true;
                            }
                            if let Some(s) = size_part {
                                if has_prev {
                                    job.append(
                                        " · ",
                                        0.0,
                                        egui::TextFormat::simple(
                                            small_font.clone(),
                                            pal.text_3,
                                        ),
                                    );
                                }
                                job.append(
                                    &s,
                                    0.0,
                                    egui::TextFormat::simple(mono_small, pal.text_2),
                                );
                                has_prev = true;
                            }
                            if has_prev {
                                job.append(
                                    " · ",
                                    0.0,
                                    egui::TextFormat::simple(
                                        small_font.clone(),
                                        pal.text_3,
                                    ),
                                );
                            }
                            job.append(
                                &folders_part,
                                0.0,
                                egui::TextFormat::simple(small_font, pal.text_3),
                            );
                            ui.label(job);
                            ui.end_row();
                        }
                    });
                if let Some(total) = &grand_summary_text {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("Tracked total: {total}"))
                            .monospace()
                            .small()
                            .color(pal.text_2),
                    );
                }
                ui.add_space(4.0);
                egui::CollapsingHeader::new("Folders for each store")
                    .id_salt("store_folders")
                    .show(ui, |ui| {
                        for library in &mut self.config.provider_libraries {
                            ui.strong(library.provider.display_name());
                            folders_changed |=
                                render_library_folders(ui, pal, library, platform);
                            ui.add_space(6.0);
                        }
                    });
            },
        );
        if find_clicked {
            self.scan_libraries_into_config();
        }
        if let Some((provider, enabled)) = toggled {
            let total_here = provider_stats.get(&provider).map_or(0, |s| s.total_games);
            self.announce_store_toggle(provider, enabled, total_here);
        }
        if toggled.is_some() || folders_changed {
            self.discovered_steam_accounts =
                gather_steam_accounts(&self.config.provider_libraries);
            self.persist_config();
        }
    }

    /// Labels for Steam accounts, used by every multi-account game.
    pub(super) fn render_steam_accounts(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let accounts = self.gather_known_accounts();
        let mut changed = false;
        settings_section(
            ui,
            pal,
            glass_frame_1(pal),
            "settings_steam_accounts",
            "Steam accounts",
            false,
            |ui| {
                if !accounts.is_empty() {
                    ui.small(
                        egui::RichText::new(format!("{} account(s)", accounts.len()))
                            .color(pal.text_3),
                    );
                }
            },
            |ui| {
                ui.label(
                    egui::RichText::new(
                        "Label Steam account IDs globally (accepts 32-bit Account IDs or 17-digit SteamID64s). \
                         Labels apply across every multi-account or family-shared Steam game.",
                    )
                    .color(pal.text_2),
                );
                ui.separator();
                if accounts.is_empty() {
                    ui.small(
                        egui::RichText::new("No Steam accounts discovered yet. Add an ID below or run Find games now.")
                            .color(pal.text_3),
                    );
                } else {
                    changed |= self.render_account_label_rows(ui, pal, &accounts);
                }
                ui.add_space(6.0);
                changed |= self.render_add_account_label(ui, pal);
            },
        );
        if changed {
            self.persist_config();
        }
    }

    /// Accounts found on this PC, labelled by the user, or owning a game's save folder.
    fn gather_known_accounts(&self) -> BTreeSet<SteamAccountId> {
        let discovered = self
            .discovered_steam_accounts
            .iter()
            .map(|a| a.account.clone());
        let labelled = self.config.steam_account_labels.keys().cloned();
        let in_games = self
            .config
            .games
            .iter()
            .flat_map(|g| g.steam_account_roots())
            .map(|r| r.account);
        discovered.chain(labelled).chain(in_games).collect()
    }

    /// One row per account: id (SteamID64 on hover), Steam name, label editor. Returns whether
    /// a label changed.
    fn render_account_label_rows(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        accounts: &BTreeSet<SteamAccountId>,
    ) -> bool {
        let mut changed = false;
        let label_w = steam_label_input_width(ui.available_width());
        egui::Grid::new("steam_account_labels_grid")
            .num_columns(3)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                for account in accounts {
                    match self.render_account_label_row(ui, pal, account, label_w) {
                        LabelEdit::Unchanged => {}
                        LabelEdit::Saved(label) => {
                            self.config.set_steam_account_label(account, &label);
                            changed = true;
                        }
                        LabelEdit::Cleared => {
                            self.config.set_steam_account_label(account, "");
                            self.steam_account_drafts.remove(account);
                            changed = true;
                        }
                    }
                    ui.end_row();
                }
            });
        changed
    }

    fn render_account_label_row(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        account: &SteamAccountId,
        label_w: f32,
    ) -> LabelEdit {
        let persona = display_name_of(&self.discovered_steam_accounts, account)
            .map(str::to_string);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(account.as_str()).monospace())
                .on_hover_text(format!("SteamID64: {}", account.steam_id64()));
            if let Some(persona) = &persona {
                render_badge(ui, pal, persona, BadgeStyle::Subtle);
            }
        });
        let saved_label = self
            .config
            .steam_account_label(account)
            .unwrap_or_default()
            .to_string();
        let draft = self
            .steam_account_drafts
            .entry(account.clone())
            .or_insert(saved_label);
        let row_h = ui.spacing().interact_size.y;
        let response = ui.add_sized(
            egui::vec2(label_w, row_h),
            egui::TextEdit::singleline(draft)
                .hint_text("e.g. Alice, Kids, My Main")
                .desired_width(label_w),
        );
        let edit = if (response.changed() && !draft.trim().is_empty())
            || response.lost_focus()
        {
            LabelEdit::Saved(draft.clone())
        } else {
            LabelEdit::Unchanged
        };
        let has_label = self.config.steam_account_label(account).is_some();
        if has_label && ui.small_button("Clear").clicked() {
            return LabelEdit::Cleared;
        }
        edit
    }

    /// "Add account ID: [id] [label] Save label". Returns whether a label was saved.
    fn render_add_account_label(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> bool {
        let mut saved = false;
        let account = SteamAccountId::parse(&self.new_steam_account_id);
        let row_h = ui.spacing().interact_size.y;
        let add_id_w = 200.0_f32.min(ui.available_width());
        let add_label_w = steam_label_input_width(ui.available_width())
            .min(260.0)
            .min(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label("Add account ID:");
            ui.add_sized(
                egui::vec2(add_id_w, row_h),
                egui::TextEdit::singleline(&mut self.new_steam_account_id)
                    .hint_text("Account ID or SteamID64")
                    .desired_width(add_id_w),
            );
            ui.add_sized(
                egui::vec2(add_label_w, row_h),
                egui::TextEdit::singleline(&mut self.new_steam_account_label)
                    .hint_text("Label")
                    .desired_width(add_label_w),
            );
            let can_add =
                account.is_some() && !self.new_steam_account_label.trim().is_empty();
            if ui
                .add_enabled(can_add, egui::Button::new("Save label"))
                .clicked()
                && let Some(account) = &account
            {
                let label = self.new_steam_account_label.trim().to_string();
                self.config.set_steam_account_label(account, &label);
                self.steam_account_drafts.insert(account.clone(), label);
                self.new_steam_account_id.clear();
                self.new_steam_account_label.clear();
                saved = true;
            }
        });
        if !self.new_steam_account_id.trim().is_empty() && account.is_none() {
            ui.small(
                egui::RichText::new(
                    "Enter a positive Steam3 Account ID or 17-digit SteamID64.",
                )
                .color(pal.warn_fg),
            );
        }
        saved
    }

    fn gather_provider_stats(&self) -> HashMap<Provider, ProviderStorageSummary> {
        let mut stats: HashMap<Provider, ProviderStorageSummary> = HashMap::new();
        for game in &self.config.games {
            let entry = stats.entry(game.provider).or_default();
            entry.total_games += 1;
            if self.is_tracking_enabled(game) {
                entry.active_tracked += 1;
                if let Some(live) = self.live_states.get(&game.id) {
                    entry.live_bytes = entry.live_bytes.saturating_add(live.bytes);
                }
            }
            if let Some(st) = self.storage_stats.get(&game.id) {
                entry.vault_bytes = entry.vault_bytes.saturating_add(st.vault_bytes());
            }
            if self.storage_stats_loaded {
                entry.has_vault_stats = true;
            }
        }
        stats
    }

    fn announce_store_toggle(
        &mut self,
        provider: Provider,
        enabled: bool,
        tracked: usize,
    ) {
        let name = provider.display_name();
        let message = match (enabled, tracked) {
            (true, 0) => {
                format!("{name} turned on. Use Find games now to look for its games.")
            }
            (true, _) => {
                format!("{name} turned on: its {tracked} game(s) are backed up again.")
            }
            (false, 0) => format!("{name} turned off."),
            (false, _) => format!(
                "{name} turned off: {tracked} tracked game(s) paused (kept, not deleted)."
            ),
        };
        self.set_status(message, false);
    }

    pub(super) fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut changed = false;
        let mut refresh_storage = false;
        let mut refresh_ssh = false;
        let mut toggle_autostart: Option<Autostart> = None;
        let mut pending_status: Option<(String, bool)> = None;

        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.render_game_stores(ui, pal);
                ui.add_space(8.0);
                self.render_steam_accounts(ui, pal);
                ui.add_space(8.0);
                settings_section(
                    ui,
                    pal,
                    glass_frame_1(pal),
                    "settings_general",
                    "General",
                    false,
                    |_| {},
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Theme:");
                            for (mode, label) in [
                                (None, "System"),
                                (Some(ThemeMode::Light), "Light"),
                                (Some(ThemeMode::Dark), "Dark"),
                            ] {
                                let active = self.config.theme_mode == mode;
                                let btn = egui::Button::new(
                                    egui::RichText::new(label)
                                        .small()
                                        .strong()
                                        .color(if active { pal.accent_contrast } else { pal.text_2 }),
                                )
                                .fill(if active { pal.accent } else { pal.glass_2 })
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    if active {
                                        pal.accent
                                    } else {
                                        pal.border_strong
                                    },
                                ))
                                .corner_radius(egui::CornerRadius::same(4));
                                if ui
                                    .add(btn)
                                    .on_hover_text("System follows your desktop's light or dark setting")
                                    .clicked()
                                {
                                    self.config.theme_mode = mode;
                                    changed = true;
                                }
                            }
                        });

                        if ui
                            .checkbox(
                                &mut self.config.sync_enabled,
                                "Keep a cloud copy (sync snapshots with GitHub or your own remote)",
                            )
                            .on_hover_text("Snapshots are always kept on this PC. With this on, they are also uploaded, and saves from your other PCs are brought here.")
                            .changed()
                        {
                            changed = true;
                            pending_status = Some((
                                if self.config.sync_enabled {
                                    if self.config.remote_configured() {
                                        "Cloud sync is on.".to_string()
                                    } else {
                                        "Cloud sync is on. Connect GitHub (or a custom remote) below to start uploading.".to_string()
                                    }
                                } else {
                                    "Cloud sync is off. Snapshots stay on this PC.".to_string()
                                },
                                false,
                            ));
                        }

                        if ui
                            .checkbox(
                                &mut self.config.run_on_system_startup,
                                "Start SaveVault when I log in (minimized)",
                            )
                            .changed()
                        {
                            changed = true;
                            toggle_autostart = Some(if self.config.run_on_system_startup {
                                Autostart::Enabled
                            } else {
                                Autostart::Disabled
                            });
                        }
                        if Platform::current() == Platform::Linux {
                            self.render_app_menu_switch(ui);
                        }

                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.label("GitHub private repository name:");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.config.repo_name)
                                        .desired_width((ui.available_width() - 380.0).max(220.0).min(ui.available_width())),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            render_external_link(
                                ui,
                                pal,
                                "Create a new repository on GitHub (https://github.com/new)",
                                "https://github.com/new",
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Local repository clone path:");
                            let mut repo_str = self.config.local_repo_path.display().to_string();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut repo_str)
                                        .desired_width((ui.available_width() - 95.0).max(200.0).min(ui.available_width())),
                                )
                                .changed()
                            {
                                self.config.local_repo_path = PathBuf::from(repo_str);
                                changed = true;
                                refresh_storage = true;
                            }
                            if ui.button("Browse...").clicked()
                                && let Some(dir) = rfd::FileDialog::new().pick_folder()
                            {
                                self.config.local_repo_path = dir;
                                changed = true;
                                refresh_storage = true;
                            }
                        });
                        if ui
                            .checkbox(
                                &mut self.config.separate_folder_per_provider,
                                "Make a separate folder in the repo per provider, per game (e.g. epic_games/metro_exodus and steam/metro_exodus)",
                            )
                            .changed()
                        {
                            changed = true;
                            refresh_storage = true;
                        }

                        ui.horizontal_wrapped(|ui| {
                            ui.label("Check all games for changes:");
                            egui::ComboBox::from_id_salt("global_sync_rate_combo")
                                .selected_text(self.config.global_sync_rate.display_label())
                                .show_ui(ui, |ui| {
                                    for (rate, label) in [
                                        (SyncRate::OnStartup, "When SaveVault starts"),
                                        (SyncRate::Manual, "Only when I click"),
                                        (
                                            SyncRate::EveryMinutes(self.custom_minutes_buffer),
                                            "Every N Minutes",
                                        ),
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut self.config.global_sync_rate,
                                                rate,
                                                label,
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                            if let SyncRate::EveryMinutes(mins) = &mut self.config.global_sync_rate
                                && ui
                                    .add(egui::DragValue::new(mins).range(1..=1440).suffix(" min"))
                                    .changed()
                            {
                                self.custom_minutes_buffer = *mins;
                                changed = true;
                            }
                        });
                    },
                );

                ui.add_space(8.0);
                self.render_retroarch_default_kbm_settings(ui, pal, &mut changed);

                ui.add_space(8.0);
                self.render_protection_settings(ui, pal, &mut changed);

                ui.add_space(8.0);
                self.render_history_settings(ui, pal);

                ui.add_space(8.0);
                settings_section(
                    ui,
                    pal,
                    glass_frame_1(pal),
                    "settings_large_saves",
                    "Large Save Splitting (GitHub & LFS Limit Protection)",
                    false,
                    |_| {},
                    |ui| {
                        if ui
                            .checkbox(
                                &mut self.config.split_large_saves,
                                "Split saves that may be too big for GitHub / GitHub LFS (with user warning)",
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Warning & split threshold (MB):");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut self.config.lfs_warning_threshold_mb)
                                        .range(1..=2048)
                                        .suffix(" MB"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            ui.label("Chunk size (MB):");
                            if ui
                                .add(
                                    egui::DragValue::new(&mut self.config.chunk_size_mb)
                                        .range(1..=95)
                                        .suffix(" MB"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        });
                        ui.small(
                            egui::RichText::new(
                                "GitHub blocks single files >100 MB (and GitHub LFS limits files to 2 GB). Splitting breaks oversized saves into verifiable SHA-256 chunks that reassemble transparently on rollback.",
                            )
                            .color(pal.text_3),
                        );
                    },
                );

                ui.add_space(8.0);
                let highlight_cloud = self.settings_highlight == Some(SettingsHighlight::CloudSignIn)
                    || self.cloud_needs_sign_in;
                let needs_credentials = !self.config.remote_configured();
                let missing_github_creds = highlight_cloud && needs_credentials;
                let mut cloud_frame = glass_frame_1(pal);
                if highlight_cloud {
                    let stroke_color = if needs_credentials {
                        pal.warn_fg
                    } else {
                        pal.accent
                    };
                    cloud_frame = cloud_frame.stroke(egui::Stroke::new(2.0, stroke_color));
                }
                let force_cloud_open = self.scroll_to_settings_highlight;
                let cloud_frame_resp = settings_section(
                    ui,
                    pal,
                    cloud_frame,
                    "settings_cloud",
                    "Cloud copy",
                    force_cloud_open,
                    |ui| {
                        if highlight_cloud {
                            render_badge(
                                ui,
                                pal,
                                if needs_credentials {
                                    "SIGN-IN NEEDED"
                                } else {
                                    "READY TO CONNECT"
                                },
                                BadgeStyle::Accent,
                            );
                        }
                    },
                    |ui| {
                    if highlight_cloud {
                        ui.add_space(4.0);
                        egui::Frame::new()
                            .fill(pal.accent_soft)
                            .stroke(egui::Stroke::new(
                                1.0,
                                if needs_credentials {
                                    pal.warn_fg
                                } else {
                                    pal.accent_border
                                },
                            ))
                            .corner_radius(egui::CornerRadius::same(5))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                let msg = if needs_credentials {
                                    "Your local repository has a cloud remote, but SaveVault has no working sign-in for it. Fill in the highlighted GitHub sign-in fields below (or set a custom remote) to resume cloud sync."
                                } else {
                                    "Sign-in details are filled in. Click Connect below to verify your cloud repository."
                                };
                                ui.label(
                                    egui::RichText::new(msg).color(if needs_credentials {
                                        pal.warn_fg
                                    } else {
                                        pal.accent_text
                                    }),
                                );
                            });
                        ui.add_space(4.0);
                    }
                    ui.small(
                        egui::RichText::new(
                            "Optional. Snapshots are stored in a private git repository; connect GitHub below, or point SaveVault at any git remote you own.",
                        )
                        .color(pal.text_3),
                    );
                    let mut custom = self
                        .config
                        .custom_remote_url
                        .as_ref()
                        .map(|u| u.expose().to_string())
                        .unwrap_or_default();
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Custom remote (instead of GitHub):");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut custom)
                                    .hint_text("git URL or folder, e.g. /mnt/nas/saves.git")
                                    .desired_width(ui.available_width()),
                            )
                            .changed()
                        {
                            self.config.custom_remote_url = if custom.trim().is_empty() {
                                None
                            } else {
                                Some(RemoteUrl::new(custom.trim()))
                            };
                            changed = true;
                        }
                    });
                    ui.separator();
                    ui.strong("GitHub");

                    let mut choice = match self.config.auth {
                        AuthMethod::ExistingSshKey { .. } => AuthKindChoice::ExistingSshKey,
                        AuthMethod::NewSshKey { .. } => AuthKindChoice::NewSshKey,
                        AuthMethod::PersonalAccessToken { .. } => AuthKindChoice::PersonalAccessToken,
                    };
                    let prev_choice = choice;

                    ui.horizontal_wrapped(|ui| {
                        ui.radio_value(
                            &mut choice,
                            AuthKindChoice::ExistingSshKey,
                            "Use Existing SSH Key",
                        );
                        ui.radio_value(
                            &mut choice,
                            AuthKindChoice::NewSshKey,
                            "Create New SSH Key",
                        );
                        ui.radio_value(
                            &mut choice,
                            AuthKindChoice::PersonalAccessToken,
                            "Personal Access Token (PAT)",
                        );
                    });

                    if choice != prev_choice {
                        let ssh_dir = dirs::home_dir()
                            .unwrap_or_else(|| PathBuf::from("."))
                            .join(".ssh");
                        let existing_user = self.config.auth.github_username().to_string();
                        let existing_pat = self.config.auth.pat_token().map(Secret::new);
                        self.config.auth = match choice {
                            AuthKindChoice::ExistingSshKey => AuthMethod::ExistingSshKey {
                                private_key_path: ssh_dir.join("id_ed25519"),
                                public_key_path: Some(ssh_dir.join("id_ed25519.pub")),
                                passphrase: Secret::default(),
                                github_username: existing_user,
                                pat_for_api: existing_pat,
                            },
                            AuthKindChoice::NewSshKey => {
                                let priv_path = ssh_dir.join("save_game_manager_ed25519");
                                AuthMethod::NewSshKey {
                                    public_key_path: public_key_path_for(&priv_path),
                                    private_key_path: priv_path,
                                    passphrase: Secret::default(),
                                    github_username: existing_user,
                                    pat_for_api: existing_pat,
                                    key_generated: false,
                                }
                            }
                            AuthKindChoice::PersonalAccessToken => AuthMethod::PersonalAccessToken {
                                token: existing_pat.unwrap_or_default(),
                                github_username: existing_user,
                            },
                        };
                        changed = true;
                        refresh_ssh = true;
                    }

                    ui.separator();
                    let is_busy = self.busy;
                    let pub_preview_snapshot = self.ssh_pub_key_preview.clone();
                    let detected_keys = detect_existing_ssh_keys();
                    let mut generated_ok: Option<String> = None;
                    let mut upload_key_request: Option<(Secret, String)> = None;
                    let mut verify_token_request: Option<Secret> = None;
                    let mut copied_pub_key = false;

                    pub(super) fn render_ssh_key_preview(
                        ui: &mut egui::Ui,
                        pal: &JizihubPalette,
                        pub_preview: &str,
                        copied_pub_key: &mut bool,
                    ) {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Public Key Preview:");
                            render_external_link(
                                ui,
                                pal,
                                "Add or manage SSH keys on GitHub",
                                "https://github.com/settings/keys",
                            );
                        });
                        if pub_preview.is_empty() {
                            ui.small(
                                egui::RichText::new(
                                    "No matching .pub file found yet at the selected path.",
                                )
                                .color(pal.text_3),
                            );
                        } else {
                            ui.horizontal_wrapped(|ui| {
                                let mut preview = pub_preview.to_string();
                                ui.add(
                                    egui::TextEdit::multiline(&mut preview)
                                        .desired_rows(2)
                                        .desired_width((ui.available_width() - 140.0).max(240.0).min(ui.available_width())),
                                );
                                if ui.button("Copy Public Key").clicked() {
                                    ui.ctx().copy_text(pub_preview.to_string());
                                    *copied_pub_key = true;
                                }
                            });
                        }
                    }

                    match &mut self.config.auth {
                        AuthMethod::ExistingSshKey {
                            private_key_path,
                            public_key_path,
                            github_username,
                            pat_for_api,
                            ..
                        } => {
                            ui.small(
                                egui::RichText::new(
                                    "Uses your existing local SSH private key over `git@github.com:<user>/<repo>.git`.",
                                )
                                .color(pal.text_3),
                            );
                            render_github_username_row(
                                ui,
                                pal,
                                github_username,
                                highlight_cloud,
                                missing_github_creds,
                                &mut changed,
                            );
                            let key_missing = missing_github_creds && !private_key_path.exists();
                            sign_in_field_frame(pal, highlight_cloud, key_missing).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if !detected_keys.is_empty() {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.small(
                                            egui::RichText::new("Detected local keys:")
                                                .color(pal.text_3),
                                        );
                                        for candidate in &detected_keys {
                                            let label = candidate
                                                .file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("key");
                                            let selected = *private_key_path == *candidate;
                                            if ui.selectable_label(selected, label).clicked() {
                                                *private_key_path = candidate.clone();
                                                *public_key_path =
                                                    Some(public_key_path_for(private_key_path));
                                                changed = true;
                                                refresh_ssh = true;
                                            }
                                        }
                                    });
                                }
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("SSH Private Key:");
                                    let mut p = private_key_path.display().to_string();
                                    let reserve = if key_missing { 210.0 } else { 95.0 };
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut p)
                                                .desired_width((ui.available_width() - reserve).max(180.0).min(ui.available_width())),
                                        )
                                        .changed()
                                    {
                                        *private_key_path = PathBuf::from(p);
                                        *public_key_path = Some(public_key_path_for(private_key_path));
                                        changed = true;
                                        refresh_ssh = true;
                                    }
                                    if ui.button("Browse...").clicked()
                                        && let Some(file) = rfd::FileDialog::new().pick_file()
                                    {
                                        *private_key_path = file;
                                        *public_key_path = Some(public_key_path_for(private_key_path));
                                        changed = true;
                                        refresh_ssh = true;
                                    }
                                    if key_missing {
                                        render_badge(ui, pal, "MISSING KEY", BadgeStyle::Accent);
                                    }
                                });
                            });
                            render_ssh_key_preview(
                                ui,
                                pal,
                                &pub_preview_snapshot,
                                &mut copied_pub_key,
                            );
                            ui.add_space(4.0);
                            ui.collapsing(
                                "Optional: Personal Access Token for automatic private repository creation",
                                |ui| {
                                    ui.small(
                                        egui::RichText::new(
                                            "Only needed if SaveVault should create the private GitHub repository via API; if you created it on github.com/new yourself, leave this blank.",
                                        )
                                        .color(pal.text_3),
                                    );
                                    let mut pat_buf = pat_for_api.as_ref().map(|pat| pat.expose().to_string()).unwrap_or_default();
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("Optional PAT:");
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut pat_buf)
                                                    .password(true)
                                                    .desired_width(ui.available_width()),
                                            )
                                            .changed()
                                        {
                                            *pat_for_api = if pat_buf.is_empty() {
                                                None
                                            } else {
                                                Some(Secret::new(pat_buf))
                                            };
                                            changed = true;
                                        }
                                    });
                                },
                            );
                        }
                        AuthMethod::NewSshKey {
                            private_key_path,
                            public_key_path,
                            passphrase,
                            github_username,
                            pat_for_api,
                            key_generated,
                        } => {
                            ui.small(
                                egui::RichText::new(
                                    "Generates a dedicated Ed25519 SSH keypair for SaveVault and helps you register it on GitHub.",
                                )
                                .color(pal.text_3),
                            );
                            render_github_username_row(
                                ui,
                                pal,
                                github_username,
                                highlight_cloud,
                                missing_github_creds,
                                &mut changed,
                            );
                            let new_key_missing =
                                missing_github_creds && !(*key_generated && private_key_path.exists());
                            sign_in_field_frame(pal, highlight_cloud, new_key_missing).show(
                                ui,
                                |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("New Private Key Path:");
                                        let mut p = private_key_path.display().to_string();
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut p)
                                                    .desired_width((ui.available_width() - 150.0).max(180.0).min(ui.available_width())),
                                            )
                                            .changed()
                                        {
                                            *private_key_path = PathBuf::from(p);
                                            *public_key_path = public_key_path_for(private_key_path);
                                            changed = true;
                                            refresh_ssh = true;
                                        }
                                        if ui.button("Choose Location...").clicked()
                                            && let Some(file) = rfd::FileDialog::new()
                                                .set_file_name("save_game_manager_ed25519")
                                                .save_file()
                                        {
                                            *private_key_path = file;
                                            *public_key_path = public_key_path_for(private_key_path);
                                            changed = true;
                                            refresh_ssh = true;
                                        }
                                    });
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("Passphrase (optional):");
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(passphrase.expose_mut())
                                                    .password(true)
                                                    .desired_width(ui.available_width()),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                    let mut pat_buf = pat_for_api.as_ref().map(|pat| pat.expose().to_string()).unwrap_or_default();
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("Optional PAT (to upload key & create repo):");
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut pat_buf)
                                                    .password(true)
                                                    .desired_width(ui.available_width()),
                                            )
                                            .changed()
                                        {
                                            *pat_for_api = if pat_buf.is_empty() {
                                                None
                                            } else {
                                                Some(Secret::new(pat_buf))
                                            };
                                            changed = true;
                                        }
                                    });

                                    let priv_clone = private_key_path.clone();
                                    let pass_clone = passphrase.clone();
                                    let pat_clone = pat_for_api.clone();

                                    ui.horizontal_wrapped(|ui| {
                                        if outline_orange_button(
                                            ui,
                                            pal,
                                            true,
                                            "Generate New SSH Keypair",
                                        )
                                        .clicked()
                                        {
                                            match generate_ssh_keypair(&priv_clone, pass_clone.expose()) {
                                                Ok(pub_key) => {
                                                    *key_generated = true;
                                                    generated_ok = Some(pub_key);
                                                    changed = true;
                                                }
                                                Err(err) => {
                                                    generated_ok = Some(format!("ERR:{err}"));
                                                }
                                            }
                                        }
                                        if *key_generated || priv_clone.is_file() {
                                            render_badge(ui, pal, "Key Ready", BadgeStyle::Accent);
                                        } else if new_key_missing {
                                            render_badge(ui, pal, "KEY NEEDED", BadgeStyle::Accent);
                                        }
                                        if let Some(tok) =
                                            pat_clone.as_ref().filter(|pat| !pat.is_blank())
                                            && !pub_preview_snapshot.is_empty()
                                            && ui
                                                .add_enabled(
                                                    !is_busy,
                                                    egui::Button::new("Upload Key to GitHub (via PAT)"),
                                                )
                                                .clicked()
                                        {
                                            upload_key_request =
                                                Some((tok.clone(), pub_preview_snapshot.clone()));
                                        }
                                    });
                                },
                            );
                            render_ssh_key_preview(
                                ui,
                                pal,
                                &pub_preview_snapshot,
                                &mut copied_pub_key,
                            );
                        }
                        AuthMethod::PersonalAccessToken {
                            token,
                            github_username,
                        } => {
                            ui.small(
                                egui::RichText::new(
                                    "Connects over HTTPS using your Personal Access Token (`https://github.com/<user>/<repo>.git`). No SSH keys are required.",
                                )
                                .color(pal.text_3),
                            );
                            render_external_link(
                                ui,
                                pal,
                                "Generate a Personal Access Token on GitHub (repo scope)",
                                "https://github.com/settings/tokens/new",
                            );
                            render_github_username_row(
                                ui,
                                pal,
                                github_username,
                                highlight_cloud,
                                missing_github_creds,
                                &mut changed,
                            );
                            let pat_missing = missing_github_creds && token.is_blank();
                            sign_in_field_frame(pal, highlight_cloud, pat_missing).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    ui.label("Personal Access Token (PAT):");
                                    let reserve = if pat_missing { 330.0 } else { 230.0 };
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(token.expose_mut())
                                                .password(true)
                                                .desired_width((ui.available_width() - reserve).max(180.0).min(ui.available_width())),
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                    let tok_clone = token.clone();
                                    if outline_orange_button(
                                        ui,
                                        pal,
                                        !is_busy,
                                        "Verify Token & Fetch Username",
                                    )
                                    .clicked()
                                    {
                                        verify_token_request = Some(tok_clone);
                                    }
                                    if pat_missing {
                                        render_badge(ui, pal, "REQUIRED", BadgeStyle::Accent);
                                    }
                                });
                            });
                        }
                    }

                    if copied_pub_key {
                        self.set_status("Copied public SSH key to clipboard.", false);
                    }
                    if let Some(res) = generated_ok {
                        if let Some(err) = res.strip_prefix("ERR:") {
                            self.set_status(err.to_string(), true);
                        } else {
                            self.ssh_pub_key_preview = res;
                            self.set_status("Generated new Ed25519 SSH keypair.", false);
                        }
                    }
                    if let Some((tok, pub_key)) = upload_key_request {
                        self.start_upload_ssh_key(tok, pub_key);
                    }
                    if let Some(tok) = verify_token_request {
                        self.start_verify_token(tok);
                    }

                    ui.add_space(8.0);
                    let repo_btn_label = if self.config.custom_remote().is_some() {
                        "Test connection to the custom remote".to_string()
                    } else {
                        format!(
                            "Connect: make sure private repository '{}' exists",
                            if self.config.repo_name.is_empty() {
                                "save_game_manager"
                            } else {
                                &self.config.repo_name
                            }
                        )
                    };
                    ui.horizontal_wrapped(|ui| {
                        if accent_button(ui, pal, !self.busy, &repo_btn_label).clicked() {
                            self.start_ensure_repo();
                        }
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("Check the cloud for games from my other PCs"))
                            .clicked()
                        {
                            self.start_pull_from_remote();
                        }
                    });
                    },
                );
                if self.scroll_to_settings_highlight {
                    cloud_frame_resp
                        .response
                        .scroll_to_me(Some(egui::Align::Center));
                    self.scroll_to_settings_highlight = false;
                }
            });

        if changed {
            self.persist_config();
        }
        if refresh_storage {
            self.request_storage_refresh();
        }
        if refresh_ssh {
            self.refresh_ssh_preview();
        }
        if let Some(autostart) = toggle_autostart {
            match set_system_autostart(autostart) {
                Ok(path) => {
                    let msg = if autostart == Autostart::Enabled {
                        format!("Enabled startup launch entry at {}", path.display())
                    } else {
                        format!("Disabled startup launch entry ({})", path.display())
                    };
                    self.set_status(msg, false);
                }
                Err(err) => {
                    self.config.run_on_system_startup =
                        autostart == Autostart::Disabled;
                    self.persist_config();
                    self.set_status(
                        format!("Failed to update system startup setting: {err}"),
                        true,
                    );
                }
            }
        }
        if let Some((msg, is_err)) = pending_status {
            self.set_status(msg, is_err);
        }
    }

    pub(super) fn render_retroarch_default_kbm_settings(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        changed: &mut bool,
    ) {
        settings_section(
            ui,
            pal,
            glass_frame_1(pal),
            "settings_retroarch",
            "RetroArch Launcher & Default KBM Override Template",
            false,
            |ui| {
                render_badge(ui, pal, "NEW GAMES", BadgeStyle::Subtle);
            },
            |ui| {
                ui.small(
                    egui::RichText::new(
                        "Default Mouse & Keyboard settings applied automatically when you enable KBM overrides on a new RetroArch game.",
                    )
                    .color(pal.text_3),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("RetroArch binary / command:");
                    if ui
                        .add(
                            egui::TextEdit::singleline(
                                &mut self.config.retroarch_binary,
                            )
                            .desired_width(
                                (ui.available_width() - 120.0)
                                    .max(180.0)
                                    .min(ui.available_width()),
                            ),
                        )
                        .changed()
                    {
                        *changed = true;
                    }
                    if ui.button("Reset").clicked() {
                        self.config.retroarch_binary =
                            crate::models::default_retroarch_binary();
                        *changed = true;
                    }
                });

                ui.add_space(4.0);
                egui::CollapsingHeader::new(
                    "Default KBM Override Settings (Sensitivity & Keybindings)",
                )
                .id_salt("default_kbm_template_header")
                .default_open(false)
                .show(ui, |ui| {
                    if ui.button("Reset Template to FPS Defaults").clicked() {
                        self.config.default_kbm_profile =
                            crate::models::KbmProfile::default();
                        *changed = true;
                    }
                    let kbm_outcome = render_kbm_profile_editor(
                        ui,
                        pal,
                        "default_kbm_template",
                        None,
                        KbmRebindScope::DefaultTemplate,
                        &mut self.config.default_kbm_profile,
                        &mut self.kbm_rebind,
                    );
                    if kbm_outcome.commit {
                        self.kbm_dirty_default = false;
                        *changed = true;
                    } else if kbm_outcome.changed {
                        self.kbm_dirty_default = true;
                    }
                });
            },
        );
    }

    /// History size: fold old snapshots into one so the repository stops growing.
    pub(super) fn render_history_settings(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut compact = false;
        let is_busy = self.busy;
        settings_section(
            ui,
            pal,
            glass_frame_1(pal),
            "settings_history",
            "History size",
            false,
            |_| {},
            |ui| {
                ui.small(
                    egui::RichText::new(
                        "Every snapshot is kept forever unless you compact. Compacting folds snapshots older than the age below into a single starting point. Snapshots you gave a label are always kept, and a complete copy of the old history is saved first.",
                    )
                    .color(pal.text_3),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Keep individual snapshots for");
                    let mut days = self.compact_keep_days as i32;
                    if ui
                        .add(
                            egui::DragValue::new(&mut days)
                                .range(1..=3650)
                                .suffix(" days"),
                        )
                        .changed()
                    {
                        self.compact_keep_days = days.clamp(1, 3650) as u32;
                        self.compact_confirming = false;
                    }
                    if !self.compact_confirming {
                        if ui
                            .add_enabled(
                                !is_busy,
                                egui::Button::new("Compact older snapshots..."),
                            )
                            .clicked()
                        {
                            self.compact_confirming = true;
                        }
                    } else {
                        if accent_button(ui, pal, !is_busy, "Yes, compact now")
                            .clicked()
                        {
                            compact = true;
                        }
                        if ui.button("Cancel").clicked() {
                            self.compact_confirming = false;
                        }
                    }
                });
                if self.compact_confirming {
                    ui.small(
                        egui::RichText::new(format!(
                            "Unlabelled snapshots older than {} days can no longer be restored one by one afterwards. Your other PCs switch to the shorter history on their next sync; update SaveVault on them first.",
                            self.compact_keep_days
                        ))
                        .color(pal.warn_fg),
                    );
                }
            },
        );
        if compact {
            self.compact_confirming = false;
            self.start_compact_history(self.compact_keep_days);
        }
    }

    pub(super) fn render_protection_settings(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        changed: &mut bool,
    ) {
        settings_section(
            ui,
            pal,
            glass_frame_1(pal),
            "settings_protection",
            "Automatic protection",
            false,
            |_| {},
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("This PC is called:");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.machine_name)
                                .desired_width((ui.available_width() * 0.45).max(220.0).min(ui.available_width())),
                        )
                        .on_hover_text("Shown next to snapshots so you can tell your computers apart")
                        .changed()
                    {
                        *changed = true;
                    }
                });
                if ui
                    .checkbox(
                        &mut self.config.backup_on_game_exit,
                        "Take a snapshot when I close a game",
                    )
                    .changed()
                {
                    *changed = true;
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(
                            &mut self.config.safety_backups,
                            "Keep a safety zip before replacing files in a save folder",
                        )
                        .changed()
                    {
                        *changed = true;
                    }
                    ui.label("keep the last");
                    if ui
                        .add(
                            egui::DragValue::new(&mut self.config.safety_backup_keep)
                                .range(1..=100),
                        )
                        .changed()
                    {
                        *changed = true;
                    }
                    ui.label("per game");
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("If two PCs both have new saves for a game:");
                    egui::ComboBox::from_id_salt("conflict_policy")
                        .selected_text(self.config.conflict_policy.display_name())
                        .show_ui(ui, |ui| {
                            for p in [
                                ConflictPolicy::Ask,
                                ConflictPolicy::PreferLocal,
                                ConflictPolicy::PreferCloud,
                            ] {
                                if ui
                                    .selectable_value(
                                        &mut self.config.conflict_policy,
                                        p,
                                        p.display_name(),
                                    )
                                    .changed()
                                {
                                    *changed = true;
                                }
                            }
                        });
                });
                ui.small(
                    egui::RichText::new("Either way the other version is kept (in the timeline or as a safety zip).")
                        .color(pal.text_3),
                );
            },
        );

        ui.add_space(8.0);
        let is_busy = self.busy;
        let mut update_db_clicked = false;
        let db_ref = &self.db;
        settings_section(
            ui,
            pal,
            glass_frame_1(pal),
            "settings_finding_games",
            "Finding games and saves",
            false,
            |_| {},
            |ui| {
                if ui
                    .checkbox(
                        &mut self.config.auto_track_new_games,
                        "Protect newly installed games automatically",
                    )
                    .changed()
                {
                    *changed = true;
                }
                if ui
                    .checkbox(
                        &mut self.config.include_config_roots,
                        "Also back up game settings (graphics, key bindings) for new games",
                    )
                    .changed()
                {
                    *changed = true;
                }
                if ui
                    .checkbox(
                        &mut self.config.auto_update_detection_db,
                        "Keep the save location database up to date (weekly download from github.com/mtkennerly/ludusavi-manifest)",
                    )
                    .changed()
                {
                    *changed = true;
                }
                ui.horizontal_wrapped(|ui| {
                    match db_ref {
                        Some(db) => {
                            render_badge(ui, pal, &format!("{} GAMES KNOWN", db.len()), BadgeStyle::Accent);
                            if let Some(t) = db.meta.fetched_at {
                                ui.small(
                                    egui::RichText::new(format!("database from {}", t.format("%Y-%m-%d")))
                                        .color(pal.text_3),
                                );
                            }
                        }
                        None => {
                            render_badge(ui, pal, "DATABASE NOT LOADED", BadgeStyle::Subtle);
                            ui.small(
                                egui::RichText::new("Steam Cloud folders, smart scan and learn-while-playing still work.")
                                    .color(pal.text_3),
                            );
                        }
                    }
                    if ui.add_enabled(!is_busy, egui::Button::new("Update now")).clicked() {
                        update_db_clicked = true;
                    }
                });
                ui.add_space(4.0);
                ui.label("Never back up, for any game (one pattern per line):");
                let mut text = self.config.global_exclude_globs.join("\n");
                if ui
                    .add(
                        egui::TextEdit::multiline(&mut text)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY)
                            .hint_text("e.g. *.log\nScreenshots"),
                    )
                    .changed()
                {
                    self.config.global_exclude_globs = text
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(str::to_string)
                        .collect();
                    *changed = true;
                }
            },
        );
        if update_db_clicked {
            self.start_db_update();
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ProviderStorageSummary {
    total_games: usize,
    active_tracked: usize,
    live_bytes: u64,
    vault_bytes: u64,
    has_vault_stats: bool,
}

/// Computes a comfortable width for Steam account label inputs outside `egui::Grid`'s cell shrinking.
fn steam_label_input_width(avail_width: f32) -> f32 {
    let max_fit = (avail_width - 180.0).max(160.0);
    (avail_width * 0.42).clamp(220.0, 380.0).min(max_fit)
}

fn format_grand_provider_summary(
    active_tracked: usize,
    live_bytes: u64,
    vault_bytes: u64,
    has_vault_stats: bool,
) -> Option<String> {
    if active_tracked == 0 && vault_bytes == 0 {
        return None;
    }
    let mut parts = Vec::new();
    if active_tracked > 0 {
        parts.push(format!("{active_tracked} tracked"));
        parts.push(format!("{} live", human_bytes(live_bytes)));
    }
    if has_vault_stats && (vault_bytes > 0 || active_tracked > 0) {
        parts.push(format!("{} vault", human_bytes(vault_bytes)));
    }
    Some(parts.join(" · "))
}

fn store_summary_parts(
    library: &ProviderLibraryConfig,
    stats: &ProviderStorageSummary,
    platform: Platform,
) -> (Option<String>, Option<String>, String) {
    let found = library.library_paths.iter().filter(|p| p.exists()).count();
    let folders = if library.library_paths.is_empty() {
        match library.provider {
            Provider::Rockstar | Provider::BattleNet | Provider::Humble if platform != Platform::Windows => {
                "looked for inside Wine prefixes (Lutris, Bottles, Heroic, Faugus, ~/Games)".to_string()
            }
            _ => "no folders".to_string(),
        }
    } else if found == 0 {
        "not found on this PC".to_string()
    } else {
        format!("{found} of {} folders found", library.library_paths.len())
    };
    if stats.total_games == 0 {
        return (None, None, folders);
    }
    let count_part = if library.enabled && stats.active_tracked > 0 {
        if stats.active_tracked == stats.total_games {
            format!("{} tracked", stats.active_tracked)
        } else {
            format!(
                "{} tracked ({} paused)",
                stats.active_tracked,
                stats.total_games - stats.active_tracked
            )
        }
    } else {
        format!("{} paused", stats.total_games)
    };
    let mut size_parts = Vec::new();
    if library.enabled && stats.active_tracked > 0 {
        size_parts.push(format!("{} live", human_bytes(stats.live_bytes)));
    }
    if stats.has_vault_stats
        && (stats.vault_bytes > 0 || (library.enabled && stats.active_tracked > 0))
    {
        size_parts.push(format!("{} vault", human_bytes(stats.vault_bytes)));
    }
    let size_part = (!size_parts.is_empty()).then(|| size_parts.join(" · "));
    (Some(count_part), size_part, folders)
}

#[cfg(test)]
fn store_summary(
    library: &ProviderLibraryConfig,
    stats: &ProviderStorageSummary,
    platform: Platform,
) -> String {
    let (count_part, size_part, folders) =
        store_summary_parts(library, stats, platform);
    let mut parts = Vec::new();
    if let Some(c) = count_part {
        parts.push(c);
    }
    if let Some(s) = size_part {
        parts.push(s);
    }
    parts.push(folders);
    parts.join(" · ")
}

/// The folders one store is looked for in. Returns whether the user changed them.
fn render_library_folders(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    library: &mut ProviderLibraryConfig,
    platform: Platform,
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        if ui.button("Add Library Folder...").clicked()
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
            && !library.library_paths.contains(&dir)
        {
            library.library_paths.push(dir);
            changed = true;
        }
        if ui.button("Reset to Platform Defaults").clicked() {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            library.library_paths =
                default_library_paths(library.provider, platform, &home);
            changed = true;
        }
    });
    let mut remove_idx = None;
    for (idx, path) in library.library_paths.iter_mut().enumerate() {
        ui.horizontal_wrapped(|ui| {
            let exists = path.exists();
            render_badge(
                ui,
                pal,
                if exists { "FOUND" } else { "MISSING" },
                if exists {
                    BadgeStyle::Accent
                } else {
                    BadgeStyle::Subtle
                },
            );
            let mut path_str = path.display().to_string();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut path_str).desired_width(
                        (ui.available_width() - 90.0)
                            .max(180.0)
                            .min(ui.available_width()),
                    ),
                )
                .changed()
            {
                *path = PathBuf::from(path_str);
                changed = true;
            }
            if ui.button("Remove").clicked() {
                remove_idx = Some(idx);
            }
        });
    }
    if let Some(i) = remove_idx {
        library.library_paths.remove(i);
        changed = true;
    }
    changed
}

/// What the user did with one account's label this frame.
enum LabelEdit {
    Unchanged,
    Saved(String),
    Cleared,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_summary_includes_totals_when_tracked_and_hides_size_when_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let existing_dir = tmp.path().join("steam");
        fs::create_dir_all(&existing_dir).unwrap();
        let mut library = ProviderLibraryConfig {
            provider: Provider::Steam,
            enabled: true,
            library_paths: vec![existing_dir],
        };

        let empty = ProviderStorageSummary::default();
        assert_eq!(
            store_summary(&library, &empty, Platform::Linux),
            "1 of 1 folders found"
        );

        let with_live_and_vault = ProviderStorageSummary {
            total_games: 3,
            active_tracked: 3,
            live_bytes: 2 * 1024 * 1024,
            vault_bytes: 5 * 1024 * 1024,
            has_vault_stats: true,
        };
        assert_eq!(
            store_summary(&library, &with_live_and_vault, Platform::Linux),
            "3 tracked · 2.0 MB live · 5.0 MB vault · 1 of 1 folders found"
        );

        let live_only_pending = ProviderStorageSummary {
            total_games: 2,
            active_tracked: 2,
            live_bytes: 1024,
            vault_bytes: 0,
            has_vault_stats: false,
        };
        assert_eq!(
            store_summary(&library, &live_only_pending, Platform::Linux),
            "2 tracked · 1.0 KB live · 1 of 1 folders found"
        );

        library.enabled = false;
        let paused_with_vault = ProviderStorageSummary {
            total_games: 2,
            active_tracked: 0,
            live_bytes: 0,
            vault_bytes: 3 * 1024 * 1024,
            has_vault_stats: true,
        };
        assert_eq!(
            store_summary(&library, &paused_with_vault, Platform::Linux),
            "2 paused · 3.0 MB vault · 1 of 1 folders found"
        );
    }

    #[test]
    fn steam_label_input_width_stays_wide_across_screen_sizes() {
        let narrow = steam_label_input_width(360.0);
        let medium = steam_label_input_width(800.0);
        let wide = steam_label_input_width(1400.0);
        assert!(narrow >= 160.0, "narrow={narrow}");
        assert!((220.0..=380.0).contains(&medium), "medium={medium}");
        assert!((220.0..=380.0).contains(&wide), "wide={wide}");
    }
}
