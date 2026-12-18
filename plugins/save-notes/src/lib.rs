//! Save notes: a SaveVault plugin that keeps a note per game next to the list of its save files.
//! It is the worked example of `docs/PLUGINS.md`: a tab, three host methods, one event.

use savevault_plugin_api::guest::{Plugin, Ui, call};
use savevault_plugin_api::{
    ButtonTone, Event, GameInfo, Gap, RenderInput, Reply, Request, SaveFile, TextSize,
    Tone,
};

#[derive(Default)]
pub struct SaveNotes {
    games: Option<Vec<GameInfo>>,
    chosen: usize,
    note: String,
    saved_note: String,
    files: Vec<SaveFile>,
    loaded_for: Option<String>,
    problem: Option<String>,
}

impl SaveNotes {
    fn load_games(&mut self) {
        match call(&Request::GamesList) {
            Reply::Ok(value) => {
                let games: Vec<GameInfo> =
                    serde_json::from_value(value).unwrap_or_default();
                if let Reply::Ok(serde_json::Value::String(selected)) =
                    call(&Request::GamesSelected)
                    && let Some(at) = games.iter().position(|g| g.id == selected)
                {
                    self.chosen = at;
                }
                self.games = Some(games);
            }
            Reply::Error(err) => self.problem = Some(err),
        }
    }

    fn load_game(&mut self, game: &GameInfo) {
        self.loaded_for = Some(game.id.clone());
        self.files = match call(&Request::SavesList {
            game: game.id.clone(),
        }) {
            Reply::Ok(value) => serde_json::from_value(value).unwrap_or_default(),
            Reply::Error(err) => {
                self.problem = Some(err);
                Vec::new()
            }
        };
        self.note = match call(&Request::StorageGet {
            key: note_key(&game.id),
        }) {
            Reply::Ok(serde_json::Value::String(text)) => text,
            _ => String::new(),
        };
        self.saved_note = self.note.clone();
    }

    fn save_note(&mut self, game: &str) {
        match call(&Request::StorageSet {
            key: note_key(game),
            value: serde_json::Value::String(self.note.clone()),
        }) {
            Reply::Ok(_) => self.saved_note = self.note.clone(),
            Reply::Error(err) => self.problem = Some(err),
        }
    }
}

fn note_key(game: &str) -> String {
    format!("note:{game}")
}

impl Plugin for SaveNotes {
    fn render(&mut self, ui: &mut Ui, _input: &RenderInput) {
        if self.games.is_none() {
            self.load_games();
        }
        let games = self.games.clone().unwrap_or_default();
        ui.heading("Save notes");
        ui.muted("A note per game, kept by this plugin. SaveVault backs up the saves themselves.");
        ui.gap(Gap::Group);
        if let Some(problem) = &self.problem {
            ui.notice(Tone::Error, |ui| ui.text(problem.clone()));
            ui.gap(Gap::Item);
        }
        if games.is_empty() {
            ui.text("No games are tracked yet.");
            return;
        }
        let names: Vec<String> = games.iter().map(|g| g.name.clone()).collect();
        ui.choice("game", &names, &mut self.chosen);
        let game = games[self.chosen.min(games.len() - 1)].clone();
        if self.loaded_for.as_deref() != Some(game.id.as_str()) {
            self.load_game(&game);
        }
        ui.gap(Gap::Group);
        ui.card(|ui| {
            ui.row(|ui| {
                ui.styled_text(game.name.clone(), Tone::Normal, TextSize::Section);
                if game.running {
                    ui.badge("Playing", Tone::Accent);
                }
            });
            ui.gap(Gap::Item);
            ui.text_area(
                "note",
                &mut self.note,
                "Where am I? What should I not forget?",
            );
            ui.gap(Gap::Tight);
            ui.row(|ui| {
                if self.note == self.saved_note {
                    ui.disabled_button("save", "Saved", ButtonTone::Secondary);
                } else if ui.button("save", "Save note", ButtonTone::Primary) {
                    self.save_note(&game.id);
                }
            });
        });
        ui.gap(Gap::Group);
        ui.subcard(|ui| {
            ui.styled_text(
                format!("{} save files", self.files.len()),
                Tone::Normal,
                TextSize::Label,
            );
            for file in self.files.iter().take(30) {
                ui.row(|ui| {
                    ui.mono(file.path.clone());
                    ui.muted(format!("{} bytes", file.size));
                });
            }
            if self.files.len() > 30 {
                ui.muted(format!("and {} more", self.files.len() - 30));
            }
        });
    }

    fn event(&mut self, event: &Event) {
        if let Event::GameSelected { game: Some(id) } = event
            && let Some(at) = self
                .games
                .as_ref()
                .and_then(|games| games.iter().position(|g| &g.id == id))
        {
            self.chosen = at;
        }
    }
}

savevault_plugin_api::export_plugin!(SaveNotes);

#[cfg(test)]
mod tests {
    use super::*;
    use savevault_plugin_api::guest::{render_json, testing};
    use savevault_plugin_api::{Interaction, Node};
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_note_is_kept_through_the_host_when_save_is_clicked() {
        let stored: Arc<Mutex<Option<serde_json::Value>>> = Arc::default();
        let store = stored.clone();
        testing::answer_with(move |request| match request {
            Request::GamesList => Reply::Ok(serde_json::json!([{
                "id": "steam:elden_ring", "name": "ELDEN RING", "store": "steam",
                "save_folders": ["/saves"], "running": false
            }])),
            Request::SavesList { .. } => Reply::Ok(serde_json::json!([
                { "folder": 0, "path": "ER0000.sl2", "size": 28_967_888 }
            ])),
            Request::StorageSet { value, .. } => {
                *store.lock().unwrap() = Some(value.clone());
                Reply::Ok(serde_json::Value::Null)
            }
            _ => Reply::Error("not here".into()),
        });
        let mut plugin = SaveNotes::default();
        let frame = |plugin: &mut SaveNotes, interactions: Vec<Interaction>| -> Node {
            let input = RenderInput {
                width: 600.0,
                dark: false,
                interactions,
            };
            serde_json::from_slice(&render_json(
                plugin,
                &serde_json::to_vec(&input).unwrap(),
            ))
            .unwrap()
        };

        frame(&mut plugin, Vec::new());
        frame(
            &mut plugin,
            vec![Interaction::Text {
                key: "note".into(),
                value: "Before Margit".into(),
            }],
        );
        let tree = frame(
            &mut plugin,
            vec![Interaction::Clicked { key: "save".into() }],
        );

        assert_eq!(
            *stored.lock().unwrap(),
            Some(serde_json::json!("Before Margit"))
        );
        assert!(serde_json::to_string(&tree).unwrap().contains("ER0000.sl2"));
    }
}
