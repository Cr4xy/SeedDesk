//! Prompt before closing when Model::unsaved is set; a refused save keeps the window open with its
//! notice.
//! The model runs on its own thread, so replies are matched against older answers by request
//! serial.

use crate::shared::controls::Look;
use crate::shared::document::{question::Choice, Question, Unsaved};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsavedForm {
    /// What the settings are called in a sentence: `the example settings`.
    pub what: String,
    /// The row — by its action id, or its id when it has none — whose press
    /// saves them.
    pub save: String,
}

#[derive(Debug, Default)]
pub struct Leaving {
    unsaved: Option<UnsavedForm>,
    question: Option<Question<Unsaved>>,
    /// The serial of the save pressed on the way out: the window closes once
    /// the model's answer to it says nothing is unsaved.
    saving: Option<u64>,
    close: bool,
    waiting_message: Option<String>,
    waiting_owned: Option<crate::shared::regional::OwnedMessage>,
}

impl Leaving {
    pub fn new(unsaved: Option<UnsavedForm>) -> Self {
        Self {
            unsaved,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn unsaved(&self) -> Option<&UnsavedForm> {
        self.unsaved.as_ref()
    }

    #[must_use]
    pub const fn question(&self) -> Option<&Question<Unsaved>> {
        self.question.as_ref()
    }

    pub fn question_mut(&mut self) -> Option<&mut Question<Unsaved>> {
        self.question.as_mut()
    }

    #[must_use]
    pub const fn asking(&self) -> bool {
        self.question.is_some()
    }

    pub fn ask(&mut self) -> bool {
        let Some(unsaved) = &self.unsaved else {
            return false;
        };
        self.waiting_message = None;
        self.waiting_owned = None;
        self.question = Some(Question::save_settings_closing(&unsaved.what));
        true
    }

    /// Reword the standing question while keeping its answer, focus and save.
    pub fn refresh_language(&mut self) -> bool {
        if let Some(owned) = &self.waiting_owned {
            if let Ok(message) = crate::shared::regional::render_message(owned) {
                self.waiting_message = Some(message);
            }
        }
        let Some(question) = &mut self.question else {
            return false;
        };
        if let Some(message) = &self.waiting_message {
            question.reword(
                crate::localization::text("Save changes?"),
                message,
                &[crate::localization::text("Cancel")],
            )
        } else {
            question.refresh_language()
        }
    }

    /// Replace only the model's description, preserving the standing question/save.
    pub fn refresh_language_with_unsaved(&mut self, unsaved: Option<UnsavedForm>) -> bool {
        self.unsaved = unsaved;
        let changed = match (&mut self.question, &self.unsaved) {
            (Some(question), Some(unsaved)) if self.waiting_message.is_none() => {
                question.refresh_settings_context(&unsaved.what)
            }
            _ => false,
        };
        self.refresh_language() || changed
    }
    pub fn wait_for_message(
        &mut self,
        serial: u64,
        message: crate::shared::regional::OwnedMessage,
    ) -> Result<(), String> {
        let rendered = crate::shared::regional::render_message(&message)?;
        self.wait_for(serial, &rendered);
        self.waiting_owned = Some(message);
        Ok(())
    }

    pub fn answered(&mut self) {
        self.question = None;
        self.waiting_message = None;
        self.waiting_owned = None;
    }

    pub fn saving(&mut self, serial: u64) {
        self.saving = Some(serial);
    }

    /// Wait for an already-running save while still offering immediate Cancel.
    pub fn wait_for(&mut self, serial: u64, message: &str) {
        self.saving(serial);
        self.waiting_owned = None;
        self.waiting_message = Some(message.into());
        self.question = Some(Question::new(
            crate::localization::text("Save changes?"),
            message,
            vec![Choice::new(
                Unsaved::Cancel,
                crate::localization::text("Cancel"),
                Look::Plain,
            )],
            0,
        ));
    }

    /// Withdraw this close attempt. A later save answer may update the known
    /// unsaved state, but cannot close the window.
    pub fn cancel(&mut self) {
        self.question = None;
        self.waiting_message = None;
        self.waiting_owned = None;
        self.saving = None;
        self.close = false;
    }

    #[must_use]
    pub const fn waiting(&self) -> bool {
        self.saving.is_some()
    }

    pub fn may_close(&mut self) {
        self.close = true;
    }

    pub fn heard(&mut self, serial: u64, unsaved: Option<UnsavedForm>) {
        self.unsaved = unsaved;
        if self.saving.is_some_and(|sent| serial >= sent) {
            self.saving = None;
            self.question = None;
            self.waiting_message = None;
            self.waiting_owned = None;
            // A save the model refused leaves the window open, with the
            // notice the model gave saying why.
            if self.unsaved.is_none() {
                self.close = true;
            }
        }
    }

    pub fn take_close(&mut self) -> bool {
        std::mem::take(&mut self.close)
    }
}

#[cfg(test)]
mod tests {
    use super::{Leaving, UnsavedForm};

    fn unsaved() -> UnsavedForm {
        UnsavedForm {
            what: "the example settings".to_owned(),
            save: "save".to_owned(),
        }
    }

    #[test]
    fn cancelled_wait_never_closes_on_a_late_save_answer() {
        let mut leaving = Leaving::new(Some(unsaved()));
        leaving.wait_for(4, "Applying your appearance changes…");
        assert!(leaving.waiting());
        assert_eq!(leaving.question().unwrap().choices().len(), 1);
        leaving.cancel();
        leaving.heard(4, None);
        assert!(!leaving.asking());
        assert!(!leaving.waiting());
        assert!(!leaving.take_close());
    }

    #[test]
    fn nothing_unsaved_asks_nothing() {
        let mut leaving = Leaving::new(None);
        assert!(!leaving.ask());
        assert!(!leaving.asking());
    }

    #[test]
    fn the_question_names_the_settings() {
        let mut leaving = Leaving::new(Some(unsaved()));
        assert!(leaving.ask());
        let question = leaving.question().expect("asked");
        assert_eq!(question.title(), "Save changes?");
        assert_eq!(
            question.message(),
            "Changes to the example settings are lost if the window closes without saving \
             them."
        );
    }

    /// Only the answer to the save itself decides, and a refused save keeps
    /// the window open.
    #[test]
    fn the_window_closes_once_the_save_is_answered_with_nothing_unsaved() {
        let mut leaving = Leaving::new(Some(unsaved()));
        leaving.saving(4);
        leaving.heard(3, None);
        assert!(!leaving.take_close(), "an older answer decides nothing");
        leaving.heard(4, Some(unsaved()));
        assert!(
            !leaving.take_close(),
            "a refused save keeps the window open"
        );
        leaving.saving(5);
        leaving.heard(5, None);
        assert!(leaving.take_close());
        assert!(!leaving.take_close(), "told once");
    }
}
