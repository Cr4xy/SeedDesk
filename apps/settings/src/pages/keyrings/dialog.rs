//! Confirmation dialogs for deletions; never asks for a keyring password because logging in unlocks
//! the login keyring.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    DeleteKeyring { collection: String, label: String },
    DeleteItem { item: String, label: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    pub kind: Kind,
}

pub const DELETE_BUTTON: &str = "Delete";
pub const CANCEL_BUTTON: &str = "Cancel";

impl Dialog {
    #[must_use]
    pub const fn new(kind: Kind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub fn title(&self) -> String {
        match &self.kind {
            Kind::DeleteKeyring { label, .. } => {
                title_with_label("Delete {label}", "Delete keyring:", label)
            }
            Kind::DeleteItem { label, .. } => {
                title_with_label("Delete {label}", "Delete item:", label)
            }
        }
    }

    #[must_use]
    pub fn note(&self) -> &'static str {
        match &self.kind {
            Kind::DeleteKeyring { .. } => crate::service_locale::text(
                "Everything in this keyring goes with it, and none of it can be recovered.",
            ),
            Kind::DeleteItem { .. } => crate::service_locale::text(
                "This item and the secret in it go for good, and neither can be recovered.",
            ),
        }
    }

    #[must_use]
    pub fn confirm_label(&self) -> &'static str {
        crate::service_locale::text(DELETE_BUTTON)
    }
}

// Secret Service labels have no bound matching Catalog's argument limit.
// Keep the ordinary named title where it fits; otherwise render a complete
// owned heading and carry the full provider label as independent raw detail.
fn title_with_label(key: &'static str, heading: &'static str, label: &str) -> String {
    crate::service_locale::deferred_with_raw_fallback(key, "label", label, heading).into()
}

#[cfg(test)]
mod tests {
    use super::{Dialog, Kind, CANCEL_BUTTON, DELETE_BUTTON};

    #[test]
    fn deleting_asks_nothing_and_says_what_will_be_lost() {
        for kind in [
            Kind::DeleteKeyring {
                collection: "/c/backups".to_owned(),
                label: "Backups".to_owned(),
            },
            Kind::DeleteItem {
                item: "/c/login/1".to_owned(),
                label: "Mail".to_owned(),
            },
        ] {
            let dialog = Dialog::new(kind);
            assert_eq!(dialog.confirm_label(), DELETE_BUTTON);
            assert!(dialog.note().contains("recovered"));
            assert!(dialog.title().starts_with("Delete "));
        }
        assert_eq!(CANCEL_BUTTON, "Cancel");
    }

    #[test]
    fn nothing_a_dialog_says_names_a_machine() {
        for kind in [
            Kind::DeleteKeyring {
                collection: "/org/freedesktop/secrets/collection/backups".to_owned(),
                label: "Backups".to_owned(),
            },
            Kind::DeleteItem {
                item: "/org/freedesktop/secrets/collection/login/1".to_owned(),
                label: "Mail".to_owned(),
            },
        ] {
            let dialog = Dialog::new(kind);
            for word in [
                dialog.title(),
                dialog.note().to_owned(),
                dialog.confirm_label().to_owned(),
            ] {
                assert!(!word.contains("/org/"), "{word:?}");
                assert!(!word.contains("org.freedesktop"), "{word:?}");
            }
        }
    }
}
