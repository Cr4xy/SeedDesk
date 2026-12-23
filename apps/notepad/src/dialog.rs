//! In-window modal panels (naming Notepad files, Go to line, and Save-changes confirmation); file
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
    /// Reload a tab whose edits there is no room to keep for Undo.
    Reload {
        id: String,
        file: String,
        versions: crate::app::ShownVersions,
    },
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
    pub ask: Ask,
}

/// What the panel's one line asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The name of a Notepad file.
    Name,
    /// A line to go to, or a line and a column.
    Line,
}

impl NamePrompt {
    /// What the line itself is called.
    pub fn field_label(&self) -> &'static str {
        crate::messages::text(match self.ask {
            Ask::Name => "Name:",
            Ask::Line => "Line:",
        })
    }

    pub fn accept_label(&self) -> &'static str {
        crate::messages::text(match self.ask {
            Ask::Line => "Go",
            Ask::Name if self.close_after => "Save and close",
            Ask::Name => "Save",
        })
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
