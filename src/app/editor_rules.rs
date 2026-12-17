//! What the save editor does before it throws away what the player typed, decided without any
//! window: opening another file, reloading the same one and closing the window all replace
//! the text in the editor, so with unsaved edits they ask first.

use std::path::{Path, PathBuf};

/// What waits for the player's answer about unsaved edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AfterDiscard {
    /// Show this file in the editor (the same file again is "Reload from disk").
    Open(PathBuf),
    CloseWindow,
}

/// The question "discard your unsaved edits?", while it is asked.
#[derive(Debug, Default)]
pub(super) struct DiscardPrompt {
    waiting: Option<AfterDiscard>,
}

impl DiscardPrompt {
    /// The player wants `file` in the editor. `unsaved` is the file with edits that have not
    /// been saved, if there is one. Returns the file to open now, or `None` while the player
    /// is asked first.
    pub(super) fn open_file(
        &mut self,
        file: PathBuf,
        unsaved: Option<&Path>,
    ) -> Option<PathBuf> {
        if unsaved.is_none() {
            return Some(file);
        }
        self.waiting = Some(AfterDiscard::Open(file));
        None
    }

    /// The window is being closed. True when it may close now.
    pub(super) fn close_window(&mut self, unsaved: Option<&Path>) -> bool {
        if unsaved.is_none() {
            return true;
        }
        self.waiting = Some(AfterDiscard::CloseWindow);
        false
    }

    pub(super) fn waiting(&self) -> Option<&AfterDiscard> {
        self.waiting.as_ref()
    }

    /// "Discard my edits": what was waiting goes ahead.
    pub(super) fn discard(&mut self) -> Option<AfterDiscard> {
        self.waiting.take()
    }

    /// "Keep editing": nothing happens, and nothing is lost.
    pub(super) fn keep_editing(&mut self) {
        self.waiting = None;
    }
}

/// The sentence the question starts with.
pub(super) fn discard_question(file: &Path, after: &AfterDiscard) -> String {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.display().to_string());
    let consequence = match after {
        AfterDiscard::Open(next) if next == file => {
            "Reloading it from the disk replaces what you typed.".to_string()
        }
        AfterDiscard::Open(next) => format!(
            "Opening {} replaces what you typed.",
            next.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| next.display().to_string())
        ),
        AfterDiscard::CloseWindow => {
            "Closing SaveVault loses what you typed.".to_string()
        }
    };
    format!("You have unsaved changes to {name}. {consequence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unsaved() -> PathBuf {
        PathBuf::from("/saves/slot.json")
    }

    #[test]
    fn with_nothing_unsaved_the_next_file_opens_at_once() {
        let mut prompt = DiscardPrompt::default();

        let opened = prompt.open_file("/saves/other.json".into(), None);

        assert_eq!(opened, Some(PathBuf::from("/saves/other.json")));
        assert_eq!(prompt.waiting(), None);
    }

    #[test]
    fn with_unsaved_edits_opening_a_file_asks_first_and_opens_nothing() {
        let mut prompt = DiscardPrompt::default();

        let opened = prompt.open_file("/saves/other.json".into(), Some(&unsaved()));

        assert_eq!(opened, None);
        assert_eq!(
            prompt.waiting(),
            Some(&AfterDiscard::Open("/saves/other.json".into()))
        );
    }

    #[test]
    fn reloading_the_same_file_asks_too() {
        let mut prompt = DiscardPrompt::default();

        let opened = prompt.open_file(unsaved(), Some(&unsaved()));

        assert_eq!(opened, None);
        assert_eq!(prompt.waiting(), Some(&AfterDiscard::Open(unsaved())));
    }

    #[test]
    fn discarding_lets_what_waited_go_ahead_once() {
        let mut prompt = DiscardPrompt::default();
        prompt.open_file("/saves/other.json".into(), Some(&unsaved()));

        let first = prompt.discard();
        let second = prompt.discard();

        assert_eq!(first, Some(AfterDiscard::Open("/saves/other.json".into())));
        assert_eq!(second, None);
    }

    #[test]
    fn keeping_the_edits_drops_the_request() {
        let mut prompt = DiscardPrompt::default();
        prompt.open_file("/saves/other.json".into(), Some(&unsaved()));

        prompt.keep_editing();

        assert_eq!(prompt.waiting(), None);
        assert_eq!(prompt.discard(), None);
    }

    #[test]
    fn closing_the_window_asks_only_when_something_is_unsaved() {
        let mut prompt = DiscardPrompt::default();

        assert!(prompt.close_window(None));
        assert!(!prompt.close_window(Some(&unsaved())));
        assert_eq!(prompt.waiting(), Some(&AfterDiscard::CloseWindow));
    }

    #[test]
    fn the_question_names_the_file_and_what_would_be_lost() {
        let reload = discard_question(&unsaved(), &AfterDiscard::Open(unsaved()));
        let other = discard_question(
            &unsaved(),
            &AfterDiscard::Open("/saves/other.json".into()),
        );
        let close = discard_question(&unsaved(), &AfterDiscard::CloseWindow);

        assert!(reload.contains("slot.json") && reload.contains("Reloading"));
        assert!(other.contains("slot.json") && other.contains("other.json"));
        assert!(close.contains("Closing SaveVault"));
    }
}
