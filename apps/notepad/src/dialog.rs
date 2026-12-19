//! In-window modal panels (naming Notepad files, Replace, and Save-changes confirmation); file
//! selection runs in File Explorer via crate::chooser.

use seeddesk_app_documents::document::{Question, Unsaved};

use crate::field::TextField;

pub enum Modal {
    /// Boxed, because its line carries the shared field's whole state and
    /// would otherwise make every panel as large as itself.
    Name(Box<NamePrompt>),
    Confirm(Confirm),
    Action {
        question: Box<Question<ActionAnswer>>,
        action: PendingAction,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionAnswer {
    Proceed,
    Compare,
    Cancel,
}

pub enum PendingAction {
    OpenLink(String),
    Save(Box<crate::saves::Job>, bool),
}

pub struct NamePrompt {
    pub title: String,
    pub detail: String,
    pub complaint: Option<String>,
    pub complaint_notice: Option<crate::messages::Notice>,
    pub field: TextField,
    /// The tab the answer belongs to, by record identifier.
    pub target: String,
    pub close_after: bool,
    /// Set when the panel asks what to replace with rather than for a name:
    /// what Find looked for, how, and where, as it stood when Replace… was
    /// chosen. The field then holds the replacement.
    pub replace: Option<ReplaceAsk>,
}

/// What one Replace panel replaces: frozen when it opens, so what it does is
/// what it said it would do.
#[derive(Clone, Debug)]
pub struct ReplaceAsk {
    pub query: String,
    pub options: crate::authoring::MatchOptions,
    /// The selection, or the whole text when nothing was selected.
    pub scope: std::ops::Range<usize>,
    pub selection: bool,
    /// The match Find was showing, when it stood inside `scope`: what
    /// **Replace this one** replaces.
    pub current: Option<std::ops::Range<usize>>,
    pub version: crate::document::Version,
}

impl NamePrompt {
    pub fn accept_label(&self) -> &'static str {
        if self.replace.is_some() {
            crate::messages::text("Replace all")
        } else if self.close_after {
            crate::messages::text("Save and close")
        } else {
            crate::messages::text("Save")
        }
    }
}

pub struct Confirm {
    /// Boxed, because the question carries its laid-out answers and would
    /// otherwise make every panel as large as itself.
    pub question: Box<Question<Unsaved>>,
    /// A saved-local-note disposal question, separate from closing unsaved text.
    pub deleting_local_note: Option<u64>,
    /// The tab this is about, by record identifier.
    pub target: String,
}
