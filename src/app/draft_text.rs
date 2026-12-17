//! Text the player is typing into a field, kept apart from the value the field edits, so a
//! frame that rebuilds the field from the settings cannot throw the typing away, and a half
//! typed value is not saved or used before the player leaves the field.

use std::path::{Path, PathBuf};

/// What the player typed into the field of `key`, to be applied or refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Typed {
    pub key: String,
    pub text: String,
}

/// What the field did in the frame it was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FieldFocus {
    /// It has the keyboard focus: the player may still be typing.
    Typing,
    /// It lost the focus, or the player pressed Enter in a one-line field.
    Left,
    /// The player pressed Escape: what was typed is thrown away.
    Cancelled,
    /// None of these.
    Idle,
}

#[derive(Debug, Default)]
pub(super) struct DraftText {
    draft: Option<Draft>,
    /// Drafts of fields the player moved away from without the field noticing.
    left_behind: Vec<Typed>,
    shown_this_frame: bool,
}

#[derive(Debug)]
struct Draft {
    key: String,
    original: String,
    text: String,
}

impl Draft {
    fn typed(self) -> Option<Typed> {
        (self.text != self.original).then_some(Typed {
            key: self.key,
            text: self.text,
        })
    }
}

impl DraftText {
    /// Call once per frame, before anything is drawn. Returns what was typed into a field
    /// that is no longer on screen (another game was picked, another tab opened): it is
    /// applied the same way as text typed into a field that was left.
    pub(super) fn begin_frame(&mut self) -> Vec<Typed> {
        let mut typed = std::mem::take(&mut self.left_behind);
        if !std::mem::take(&mut self.shown_this_frame)
            && let Some(draft) = self.draft.take()
        {
            typed.extend(draft.typed());
        }
        typed
    }

    /// The text the field of `key` shows and edits this frame: what is being typed there, or
    /// `current`, the value the settings hold.
    pub(super) fn text_mut(&mut self, key: &str, current: &str) -> &mut String {
        self.shown_this_frame = true;
        if self.draft.as_ref().is_some_and(|draft| draft.key != key)
            && let Some(other) = self.draft.take()
        {
            self.left_behind.extend(other.typed());
        }
        let draft = self.draft.get_or_insert_with(|| Draft {
            key: key.to_string(),
            original: current.to_string(),
            text: current.to_string(),
        });
        &mut draft.text
    }

    /// Call after the field was drawn. Returns the typed text once, when the player left the
    /// field with something different from the value it started with.
    pub(super) fn after_field(&mut self, focus: FieldFocus) -> Option<Typed> {
        match focus {
            FieldFocus::Typing => None,
            FieldFocus::Left => self.draft.take().and_then(Draft::typed),
            FieldFocus::Cancelled => {
                self.draft = None;
                None
            }
            FieldFocus::Idle => {
                // Nothing typed: show what the settings hold next time.
                if self
                    .draft
                    .as_ref()
                    .is_some_and(|draft| draft.text == draft.original)
                {
                    self.draft = None;
                }
                None
            }
        }
    }
}

/// Why a typed folder was not taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(super) enum FolderTextProblem {
    #[error("Type the full path of the folder, or use Browse.")]
    Empty,
    #[error(
        "\"{0}\" is not a full path. Start it from the root of a drive, like /home/you/saves or C:\\Users\\you\\saves."
    )]
    NotAbsolute(String),
    #[error("\"{0}\" is a file, not a folder.")]
    IsAFile(String),
}

/// The folder a player typed as a game's save folder.
pub(super) fn parse_folder_text(text: &str) -> Result<PathBuf, FolderTextProblem> {
    let text = text.trim();
    if text.is_empty() {
        return Err(FolderTextProblem::Empty);
    }
    let path = Path::new(text);
    if !path.is_absolute() {
        return Err(FolderTextProblem::NotAbsolute(text.to_string()));
    }
    if path.is_file() {
        return Err(FolderTextProblem::IsAFile(text.to_string()));
    }
    Ok(path.to_path_buf())
}

/// The patterns in a "never back up" box: one per line, blank lines left out.
pub(super) fn exclude_patterns(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame in which the field of `key` is drawn and the player's typing is `edit`.
    fn frame(
        drafts: &mut DraftText,
        key: &str,
        current: &str,
        edit: impl FnOnce(&mut String),
        focus: FieldFocus,
    ) -> (Vec<Typed>, Option<Typed>) {
        let earlier = drafts.begin_frame();
        edit(drafts.text_mut(key, current));
        (earlier, drafts.after_field(focus))
    }

    fn append(text: &'static str) -> impl FnOnce(&mut String) {
        move |buffer| buffer.push_str(text)
    }

    #[test]
    fn typing_survives_the_frames_that_rebuild_the_field_from_the_settings() {
        let mut drafts = DraftText::default();

        frame(
            &mut drafts,
            "game",
            "/old",
            append("er"),
            FieldFocus::Typing,
        );
        frame(&mut drafts, "game", "/old", append("!"), FieldFocus::Typing);
        let _ = drafts.begin_frame();
        let shown = drafts.text_mut("game", "/old").clone();

        assert_eq!(shown, "/older!");
    }

    #[test]
    fn leaving_the_field_hands_back_what_was_typed_once() {
        let mut drafts = DraftText::default();
        frame(
            &mut drafts,
            "game",
            "/old",
            append("er"),
            FieldFocus::Typing,
        );

        let (_, left) = frame(&mut drafts, "game", "/old", |_| {}, FieldFocus::Left);
        let (_, after) = frame(&mut drafts, "game", "/old", |_| {}, FieldFocus::Idle);

        assert_eq!(
            left,
            Some(Typed {
                key: "game".into(),
                text: "/older".into()
            })
        );
        assert_eq!(after, None);
    }

    #[test]
    fn escape_throws_the_typing_away() {
        let mut drafts = DraftText::default();
        frame(
            &mut drafts,
            "game",
            "/old",
            append("er"),
            FieldFocus::Typing,
        );

        let (_, cancelled) =
            frame(&mut drafts, "game", "/old", |_| {}, FieldFocus::Cancelled);
        let (_, after) = frame(&mut drafts, "game", "/old", |_| {}, FieldFocus::Left);

        assert_eq!((cancelled, after), (None, None));
    }

    #[test]
    fn leaving_a_field_nothing_was_typed_in_hands_back_nothing() {
        let mut drafts = DraftText::default();

        let (_, left) = frame(&mut drafts, "game", "/old", |_| {}, FieldFocus::Left);

        assert_eq!(left, None);
    }

    #[test]
    fn a_field_nobody_is_typing_in_shows_the_value_the_settings_hold_now() {
        let mut drafts = DraftText::default();
        frame(&mut drafts, "game", "/old", |_| {}, FieldFocus::Idle);

        let (_, _) = frame(&mut drafts, "game", "/browsed", |_| {}, FieldFocus::Idle);
        let _ = drafts.begin_frame();
        let shown = drafts.text_mut("game", "/browsed").clone();

        assert_eq!(shown, "/browsed");
    }

    #[test]
    fn typing_in_a_field_that_leaves_the_screen_is_handed_back_at_the_next_frame() {
        let mut drafts = DraftText::default();
        frame(&mut drafts, "game", "", append("*.log"), FieldFocus::Typing);

        // The player clicks another tab: the frame after next, the field is not drawn.
        let still_on_screen = drafts.begin_frame();
        let handed_back = drafts.begin_frame();
        let nothing_more = drafts.begin_frame();

        assert!(still_on_screen.is_empty());
        assert_eq!(
            handed_back,
            [Typed {
                key: "game".into(),
                text: "*.log".into()
            }]
        );
        assert!(nothing_more.is_empty());
    }

    #[test]
    fn typing_in_one_games_field_is_not_lost_when_another_game_is_picked() {
        let mut drafts = DraftText::default();
        frame(
            &mut drafts,
            "first",
            "",
            append("*.log"),
            FieldFocus::Typing,
        );

        let (earlier, _) = frame(&mut drafts, "second", "", |_| {}, FieldFocus::Idle);
        let (later, _) = frame(&mut drafts, "second", "", |_| {}, FieldFocus::Idle);

        let typed: Vec<_> = earlier.into_iter().chain(later).collect();
        assert_eq!(
            typed,
            [Typed {
                key: "first".into(),
                text: "*.log".into()
            }]
        );
    }

    #[test]
    fn a_new_line_typed_in_the_exclude_box_stays_until_the_player_leaves() {
        let mut drafts = DraftText::default();

        frame(
            &mut drafts,
            "global",
            "*.log",
            append("\n"),
            FieldFocus::Typing,
        );
        let (_, _) = frame(&mut drafts, "global", "*.log", |_| {}, FieldFocus::Typing);
        let _ = drafts.begin_frame();
        let shown = drafts.text_mut("global", "*.log").clone();

        assert_eq!(shown, "*.log\n", "Enter started a second line");
        assert_eq!(
            exclude_patterns("*.log\n\n  Screenshots \n"),
            ["*.log", "Screenshots"]
        );
    }

    #[test]
    fn a_typed_folder_must_be_a_full_path_to_something_that_is_not_a_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("slot.sav");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(parse_folder_text("  "), Err(FolderTextProblem::Empty));
        assert_eq!(
            parse_folder_text("saves/slot"),
            Err(FolderTextProblem::NotAbsolute("saves/slot".into()))
        );
        assert!(matches!(
            parse_folder_text(file.to_str().unwrap()),
            Err(FolderTextProblem::IsAFile(_))
        ));
        assert_eq!(
            parse_folder_text(&format!(" {} ", tmp.path().display())),
            Ok(tmp.path().to_path_buf())
        );
        assert!(
            parse_folder_text(tmp.path().join("not-there-yet").to_str().unwrap())
                .is_ok(),
            "a folder on a drive that is not connected is allowed"
        );
    }
}
