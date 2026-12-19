//! Values exchanged with the shared chooser, without any UI implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Open,
    Save,
    /// A folder is the answer rather than a file in it. Pressing the verb on a
    /// selected directory chooses it instead of going into it, and the panel
    /// answers with the directory it is showing when nothing is selected.
    Folder,
}

impl Purpose {
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Open => crate::localization::text("Open a file"),
            Self::Save => crate::localization::text("Save as"),
            Self::Folder => crate::localization::text("Choose a folder"),
        }
    }

    #[must_use]
    pub fn verb(self) -> &'static str {
        match self {
            Self::Open => crate::localization::text("Open"),
            Self::Save => crate::localization::text("Save"),
            Self::Folder => crate::localization::text("Choose"),
        }
    }

    /// Whether a name is typed rather than only chosen.
    #[must_use]
    pub const fn names_a_file(self) -> bool {
        matches!(self, Self::Save)
    }

    #[must_use]
    pub const fn names_a_folder(self) -> bool {
        matches!(self, Self::Folder)
    }
}

/// One item of a place the app supplies rather than the filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What the app calls this item when it is handed back one.
    pub id: String,
    pub label: String,
    /// The smaller line under it. May be empty.
    pub detail: String,
}

/// A place that is not a directory: a list of items the app keeps itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The sidebar row this place is reached by.
    pub label: String,
    /// What is shown when nothing is in it. A place that is empty and says
    /// nothing reads as a place that is broken.
    pub when_empty: String,
    pub items: Vec<Item>,
}
