//! Snapshot timeline view with label search, size pills, direct Restore CTA, and More menu.

use super::{GameAction, SnapshotDeleteContext};
use crate::app::SaveVaultApp;
use crate::models::{CommitInfo, GameEntry, GameId, VersionKey, VersionTracking};
use crate::sync_engine::human_bytes;
use crate::ui::{
    ActionButton, Badge, ButtonState, ButtonTone, JizihubPalette, MenuButton, Noun,
    ScrollWheelBehavior, SizePill, SizeSeverity, SplitHeader, TrailingActionRow,
    combo_box, glass_frame_2, humanize_commit_subject, plural, relative_time_human,
    text_field,
};
use crate::ui::{FieldWidth, MENU_MIN_WIDTH};
use crate::ui::{FoldBelow, RowHeight};
use crate::ui::{Gap, Spacing};
use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SnapshotRowState {
    is_first: bool,
    is_latest: bool,
    is_actual_latest: bool,
    is_only: bool,
    is_busy: bool,
    in_trial: bool,
    can_try: bool,
    snap_size: Option<u64>,
    prev_size: Option<u64>,
    large_threshold_bytes: u64,
}

struct SnapshotRowContext<'a> {
    game_id: &'a GameId,
    commit: &'a CommitInfo,
    state: SnapshotRowState,
}

struct SnapshotRowOutcome {
    action: Option<GameAction>,
    toggle_label_edit: bool,
}

/// From this width the intro, the search field and the version filter share one line.
const TIMELINE_ONE_LINE_WIDTH: f32 = 680.0;

impl SaveVaultApp {
    pub(super) fn detail_timeline(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let key = (game.id.clone(), game.active_profile.clone());
        if self.commits_loaded_for.as_ref() != Some(&key) {
            self.refresh_timeline();
        }
        self.render_timeline_filter_bar(ui, pal, game);
        self.render_timeline_storage_summary(ui, pal, &game.id);
        self.render_timeline_version_checkpoints(ui, pal, game, actions);
        ui.gap(Gap::Tight);

        if self.commits.is_empty() {
            let note = if self.timeline_is_loading() {
                "Loading snapshots..."
            } else {
                "No snapshots yet. Click \"Back up now\" on the Overview tab."
            };
            ui.label(egui::RichText::new(note).color(pal.text_3));
            return;
        }

        let needle = self.commit_filter.trim().to_lowercase();
        let commits: Vec<CommitInfo> = filter_timeline_commits(
            &self.commits,
            &needle,
            self.commit_version_filter.as_ref(),
        );
        let large_threshold_bytes = self
            .config
            .lfs_warning_threshold_mb
            .saturating_mul(1024 * 1024);

        for (i, c) in commits.iter().enumerate() {
            let state = self.build_snapshot_row_state(
                game,
                c,
                i,
                &needle,
                large_threshold_bytes,
            );
            self.render_snapshot_card(ui, pal, game, c, state, actions);
            ui.gap(Gap::Tight);
        }
    }

    fn render_timeline_filter_bar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
    ) {
        let profile_desc = format!(
            "Every snapshot of \"{}\". A restore can always be undone.",
            game.profile_name(&game.active_profile)
        );
        let versions = collect_commit_versions(&self.commits);
        let intro = egui::RichText::new(profile_desc).color(pal.text_2);
        let filter_buf = &mut self.commit_filter;
        let version_filter = &mut self.commit_version_filter;
        if ui.available_width() >= TIMELINE_ONE_LINE_WIDTH {
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| ui.add(egui::Label::new(intro).truncate()),
                |ui| {
                    if !versions.is_empty() {
                        render_version_filter_combo(ui, version_filter, &versions);
                    }
                    let search = text_field(filter_buf).hint_text("Search labels...");
                    ui.add(search.desired_width(FieldWidth::Short.points()));
                },
            );
            return;
        }
        ui.label(intro);
        TrailingActionRow::new("timeline_filter_row")
            .stack_below(FoldBelow::Narrow)
            .show(
                ui,
                |ui| {
                    let search = text_field(filter_buf).hint_text("Search labels...");
                    ui.add(search.desired_width(ui.available_width()));
                },
                |ui| {
                    if !versions.is_empty() {
                        render_version_filter_combo(ui, version_filter, &versions);
                    }
                },
            );
    }

    fn render_timeline_version_checkpoints(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        if game.version_tracking == VersionTracking::Off {
            return;
        }
        let checkpoints: Vec<_> = self
            .config
            .version_checkpoints
            .iter()
            .filter(|cp| cp.game_id == game.id && cp.profile_id == game.active_profile)
            .filter_map(|cp| {
                let commit = self.commits.iter().find(|c| {
                    crate::game_version::hashes_match(&cp.commit_hash, &c.commit_hash)
                })?;
                Some((cp, commit))
            })
            .collect();
        if checkpoints.is_empty() {
            return;
        }
        ui.gap(Gap::Tight);
        let can_restore = !self.busy && game.trial.is_none();
        let can_try = can_restore && !self.running.contains(&game.id);
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.small(
                egui::RichText::new("Protected version checkpoints")
                    .strong()
                    .color(pal.text_2),
            );
            for (cp, commit) in checkpoints {
                ui.horizontal_wrapped(|ui| {
                    Badge::accent(&cp.version.name).show(ui, pal);
                    ui.small(
                        egui::RichText::new(relative_time_human(commit.unix_time))
                            .color(pal.text_3),
                    )
                    .on_hover_text(&commit.timestamp);
                    if ActionButton::secondary("Restore...")
                        .state(ButtonState::from(can_restore))
                        .show(ui, pal)
                        .clicked()
                    {
                        actions.push(GameAction::Restore(commit.clone()));
                    }
                    if ActionButton::ghost("Use temporarily...")
                        .state(ButtonState::from(can_try))
                        .show(ui, pal)
                        .clicked()
                    {
                        actions.push(GameAction::UseTemporarily(commit.clone()));
                    }
                });
            }
        });
    }

    fn render_timeline_storage_summary(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game_id: &GameId,
    ) {
        if !self.storage_stats_loaded {
            return;
        }
        let Some(st) = self.storage_stats.get(game_id) else {
            return;
        };
        if st.snapshot_count == 0 {
            return;
        }
        let snap_lbl = plural(st.snapshot_count, Noun::SNAPSHOT);
        let summary = if st.snapshot_raw_bytes > st.snapshot_bytes {
            format!(
                "{snap_lbl} · {} (holding {} of saves)",
                human_bytes(st.snapshot_bytes),
                human_bytes(st.snapshot_raw_bytes),
            )
        } else {
            format!("{snap_lbl} · {}", human_bytes(st.snapshot_bytes))
        };
        ui.small(egui::RichText::new(summary).color(pal.text_3))
            .on_hover_text(
                "Each snapshot pill shows the full save size at that point in time. Git deduplicates identical files and compresses history on disk.",
            );
    }

    fn build_snapshot_row_state(
        &self,
        game: &GameEntry,
        c: &CommitInfo,
        index: usize,
        needle: &str,
        large_threshold_bytes: u64,
    ) -> SnapshotRowState {
        let snap_size = self
            .snapshot_sizes
            .get(&c.commit_hash)
            .copied()
            .or(c.size_bytes);
        let prev_size = self
            .commits
            .iter()
            .position(|orig| orig.commit_hash == c.commit_hash)
            .and_then(|pos| self.commits.get(pos + 1))
            .and_then(|prev| {
                self.snapshot_sizes
                    .get(&prev.commit_hash)
                    .copied()
                    .or(prev.size_bytes)
            });
        let is_actual_latest = self
            .commits
            .first()
            .is_some_and(|first| first.commit_hash == c.commit_hash);
        SnapshotRowState {
            is_first: index == 0,
            is_latest: index == 0
                && needle.is_empty()
                && self.commit_version_filter.is_none(),
            is_actual_latest,
            is_only: self.commits.len() == 1,
            is_busy: self.busy,
            in_trial: game.trial.is_some(),
            can_try: !self.busy
                && game.trial.is_none()
                && !self.running.contains(&game.id),
            snap_size,
            prev_size,
            large_threshold_bytes,
        }
    }

    fn render_snapshot_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        c: &CommitInfo,
        state: SnapshotRowState,
        actions: &mut Vec<GameAction>,
    ) {
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let row_out = render_snapshot_header_row(
                ui,
                pal,
                SnapshotRowContext {
                    game_id: &game.id,
                    commit: c,
                    state,
                },
            );
            if let Some(action) = row_out.action {
                actions.push(action);
            }
            if row_out.toggle_label_edit {
                if self.editing_label_commit.as_deref() == Some(c.commit_hash.as_str())
                {
                    self.editing_label_commit = None;
                } else {
                    self.editing_label_commit = Some(c.commit_hash.clone());
                    self.editing_label_text = c.label.clone().unwrap_or_default();
                }
            }
            ui.small(
                egui::RichText::new(format!(
                    "{} · {} changed · {}",
                    humanize_commit_subject(&c.message),
                    plural(c.changed_files.len(), Noun::FILE),
                    c.short_hash
                ))
                .color(pal.text_3),
            );
            if self.editing_label_commit.as_deref() == Some(c.commit_hash.as_str()) {
                self.render_snapshot_label_editor(ui, pal, c, actions);
            }
        });
    }

    fn render_snapshot_label_editor(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        c: &CommitInfo,
        actions: &mut Vec<GameAction>,
    ) {
        let mut do_save = false;
        let mut do_clear = false;
        let label_buf = &mut self.editing_label_text;
        TrailingActionRow::new(("snapshot_label_edit", c.commit_hash.as_str()))
            .stack_below(FoldBelow::Standard)
            .show(
                ui,
                |ui| {
                    ui.add(
                        text_field(label_buf)
                            .hint_text("Snapshot label...")
                            .desired_width(ui.available_width()),
                    );
                },
                |ui| {
                    if ActionButton::primary("Save").show(ui, pal).clicked() {
                        do_save = true;
                    }
                    if ui.button("Clear").clicked() {
                        do_clear = true;
                    }
                },
            );
        if do_save {
            actions.push(GameAction::SaveLabel {
                commit: c.commit_hash.clone(),
                label: self.editing_label_text.clone(),
            });
        } else if do_clear {
            actions.push(GameAction::SaveLabel {
                commit: c.commit_hash.clone(),
                label: String::new(),
            });
        }
    }
}

fn collect_commit_versions(commits: &[CommitInfo]) -> Vec<(VersionKey, String)> {
    let mut seen: Vec<(VersionKey, String)> = Vec::new();
    for c in commits {
        if let Some(ver) = &c.game_version
            && !seen.iter().any(|(k, _)| *k == ver.key)
        {
            seen.push((ver.key.clone(), ver.name.clone()));
        }
    }
    seen
}

fn render_version_filter_combo(
    ui: &mut egui::Ui,
    selected: &mut Option<VersionKey>,
    versions: &[(VersionKey, String)],
) {
    let selected_label = selected
        .as_ref()
        .and_then(|key| {
            versions
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, n)| n.as_str())
        })
        .unwrap_or("All versions");
    combo_box("timeline_version_filter")
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            ui.selectable_value(selected, None, "All versions");
            for (key, name) in versions {
                ui.selectable_value(selected, Some(key.clone()), name.as_str());
            }
        });
}

fn filter_timeline_commits(
    commits: &[CommitInfo],
    needle: &str,
    version_filter: Option<&VersionKey>,
) -> Vec<CommitInfo> {
    commits
        .iter()
        .filter(|c| {
            let matches_ver = version_filter.is_none_or(|wanted| {
                c.game_version.as_ref().is_some_and(|v| &v.key == wanted)
            });
            let matches_text = needle.is_empty()
                || c.message.to_lowercase().contains(needle)
                || c.label
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
                || c.machine
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle)
                || c.game_version
                    .as_ref()
                    .map(|v| v.name.as_str())
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(needle);
            matches_ver && matches_text
        })
        .cloned()
        .collect()
}

fn render_snapshot_header_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    ctx: SnapshotRowContext<'_>,
) -> SnapshotRowOutcome {
    let mut action = None;
    let mut toggle_label_edit = false;
    let c = ctx.commit;
    let state = ctx.state;
    SplitHeader::new((
        "snapshot_header",
        ctx.game_id.as_str(),
        c.commit_hash.as_str(),
    ))
    .row_height(RowHeight::Control)
    .stack_below(FoldBelow::Narrow)
    .wheel(ScrollWheelBehavior::VerticalParent)
    .show(
        ui,
        |ui| render_snapshot_metadata_strip(ui, pal, c, state),
        |ui| {
            render_snapshot_more_menu(
                ui,
                pal,
                &ctx,
                &mut action,
                &mut toggle_label_edit,
            );
            if ActionButton::secondary("Restore")
                .state(ButtonState::from(!state.is_busy && !state.in_trial))
                .show(ui, pal)
                .on_disabled_hover_text("End the temporary trial first.")
                .clicked()
            {
                action = Some(GameAction::Restore(c.clone()));
            }
        },
    );
    SnapshotRowOutcome {
        action,
        toggle_label_edit,
    }
}

fn render_snapshot_metadata_strip(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    c: &CommitInfo,
    state: SnapshotRowState,
) {
    ui.label(
        egui::RichText::new(relative_time_human(c.unix_time))
            .strong()
            .color(if state.is_first {
                pal.accent_text
            } else {
                pal.text_1
            }),
    )
    .on_hover_text(&c.timestamp);
    if let Some(bytes) = state.snap_size {
        let severity = SizeSeverity::from(bytes >= state.large_threshold_bytes);
        SizePill::new(bytes, severity)
            .show(ui, pal)
            .on_hover_text(snapshot_size_tooltip(bytes, state.prev_size));
    }
    if state.is_latest {
        Badge::subtle("Latest").show(ui, pal);
    }
    if let Some(lbl) = &c.label {
        Badge::accent(lbl).show(ui, pal);
    }
    if let Some(ver) = &c.game_version {
        Badge::subtle(&ver.name).show(ui, pal);
    }
    if let Some(cp_key) = &c.checkpoint_of {
        let cp_label = c
            .game_version
            .as_ref()
            .map(|v| format!("Last save on {}", v.name))
            .unwrap_or_else(|| format!("Last save on {cp_key}"));
        ui.scope(|ui| Badge::accent(&cp_label).show(ui, pal))
            .response
            .on_hover_text("Protected from history compaction");
    }
    if let Some(m) = &c.machine {
        Badge::subtle(m).show(ui, pal);
    }
}

fn render_snapshot_more_menu(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    ctx: &SnapshotRowContext<'_>,
    action: &mut Option<GameAction>,
    toggle_label_edit: &mut bool,
) {
    let c = ctx.commit;
    let state = ctx.state;
    MenuButton::new(
        ("snapshot_more", ctx.game_id.as_str(), c.commit_hash.as_str()),
        "More",
    )
    .tone(ButtonTone::Ghost)
    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
    .show(ui, pal, |ui| {
        ui.set_min_width(MENU_MIN_WIDTH);
        if ui
            .add_enabled(state.can_try, egui::Button::new("Use temporarily..."))
            .on_hover_text(
                "Try this save for a while, then go back to your current saves",
            )
            .clicked()
        {
            *action = Some(GameAction::UseTemporarily(c.clone()));
            ui.close();
        }
        if ui
            .button("New profile from this")
            .on_hover_text(
                "Branch off: keep playing from here as a separate character / run",
            )
            .clicked()
        {
            *action = Some(GameAction::BranchProfile(c.clone()));
            ui.close();
        }
        let label_text = if c.label.is_some() {
            "Edit label"
        } else {
            "Add label"
        };
        if ui.button(label_text).clicked() {
            *toggle_label_edit = true;
            ui.close();
        }
        ui.separator();
        if ui
            .add_enabled(
                !state.is_busy && !state.in_trial,
                egui::Button::new(
                    egui::RichText::new("Delete...").color(pal.error_fg),
                ),
            )
            .on_hover_text(
                "Permanently remove this snapshot from SaveVault history (never deletes live saves)",
            )
            .on_disabled_hover_text("End the temporary trial first.")
            .clicked()
        {
            *action = Some(GameAction::DeleteSnapshot(SnapshotDeleteContext {
                commit: c.clone(),
                is_latest: state.is_actual_latest,
                is_only: state.is_only,
            }));
            ui.close();
        }
    });
}

fn snapshot_size_tooltip(bytes: u64, prev_bytes: Option<u64>) -> String {
    let mut tip = format!(
        "Uncompressed save size at this snapshot: {}",
        human_bytes(bytes)
    );
    if let Some(prev) = prev_bytes {
        if bytes > prev {
            tip.push_str(&format!(
                " (+{} vs previous snapshot)",
                human_bytes(bytes - prev)
            ));
        } else if bytes < prev {
            tip.push_str(&format!(
                " (-{} vs previous snapshot)",
                human_bytes(prev - bytes)
            ));
        } else if bytes > 0 {
            tip.push_str(" (same total size as previous snapshot)");
        }
    }
    tip.push_str("\nStored compressed and deduplicated in Git history.");
    tip
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::palette;

    #[test]
    fn timeline_snapshot_row_with_actions_dropdown_fits_narrow_widths() {
        let pal = palette(ThemeMode::Dark);
        let commit = CommitInfo {
            commit_hash: "0123456789abcdef".into(),
            short_hash: "0123456".into(),
            message: "Sync steam/elden_ring".into(),
            timestamp: "2026-12-04 09:52:48 +0100".into(),
            unix_time: chrono::Utc::now().timestamp() - 7200,
            machine: Some("rog".into()),
            label: Some("After Malenia".into()),
            changed_files: vec!["ER0000.sl2".into()],
            size_bytes: Some(138 * 1024 * 1024),
            game_version: None,
            checkpoint_of: None,
        };
        let state = SnapshotRowState {
            is_first: true,
            is_latest: true,
            is_actual_latest: true,
            is_only: false,
            is_busy: false,
            in_trial: false,
            can_try: true,
            snap_size: commit.size_bytes,
            prev_size: Some(110 * 1024 * 1024),
            large_threshold_bytes: 95 * 1024 * 1024,
        };
        let game_id = GameId::new("steam:elden_ring");

        for panel_width in [340.0_f32, 520.0, 760.0] {
            let ctx = egui::Context::default();
            let mut panel_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(panel_width + 64.0, 260.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.set_width(panel_width);
                        ui.set_max_width(panel_width);
                        let resp = ui.vertical(|ui| {
                            ui.set_width(panel_width);
                            let row_out = render_snapshot_header_row(
                                ui,
                                &pal,
                                SnapshotRowContext {
                                    game_id: &game_id,
                                    commit: &commit,
                                    state,
                                },
                            );
                            assert!(row_out.action.is_none());
                            assert!(!row_out.toggle_label_edit);
                        });
                        panel_rect = resp.response.rect;
                    });
                });
                out.textures_delta.clear();
            }
            assert!(
                panel_rect.width() <= panel_width + 1.0,
                "panel_width={panel_width}: got width {}",
                panel_rect.width()
            );
        }
    }

    #[test]
    fn timeline_snapshot_row_with_version_and_checkpoint_badges_fits_narrow_widths() {
        use crate::models::{GameVersion, VersionSource};

        let pal = palette(ThemeMode::Dark);
        let ver = GameVersion {
            key: VersionKey::new("15234567"),
            name: "build 15234567 · beta: experimental".into(),
            source: VersionSource::SteamBuild,
        };
        let commit = CommitInfo {
            commit_hash: "fedcba9876543210".into(),
            short_hash: "fedcba9".into(),
            message: "Sync steam/alpha".into(),
            timestamp: "2026-12-17 09:00:00 +0100".into(),
            unix_time: chrono::Utc::now().timestamp() - 600,
            machine: Some("desktop".into()),
            label: None,
            changed_files: vec!["world.sav".into()],
            size_bytes: Some(12 * 1024 * 1024),
            game_version: Some(ver.clone()),
            checkpoint_of: Some(ver.key.clone()),
        };
        let state = SnapshotRowState {
            is_first: false,
            is_latest: false,
            is_actual_latest: false,
            is_only: false,
            is_busy: false,
            in_trial: false,
            can_try: true,
            snap_size: commit.size_bytes,
            prev_size: None,
            large_threshold_bytes: 95 * 1024 * 1024,
        };
        let game_id = GameId::new("steam:alpha");

        for panel_width in [340.0_f32, 520.0] {
            let ctx = egui::Context::default();
            let mut panel_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(panel_width + 64.0, 260.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.set_width(panel_width);
                        ui.set_max_width(panel_width);
                        let resp = ui.vertical(|ui| {
                            ui.set_width(panel_width);
                            let _ = render_snapshot_header_row(
                                ui,
                                &pal,
                                SnapshotRowContext {
                                    game_id: &game_id,
                                    commit: &commit,
                                    state,
                                },
                            );
                        });
                        panel_rect = resp.response.rect;
                    });
                });
                out.textures_delta.clear();
            }
            assert!(
                panel_rect.width() <= panel_width + 1.0,
                "panel_width={panel_width}: got width {}",
                panel_rect.width()
            );
        }
    }
}
