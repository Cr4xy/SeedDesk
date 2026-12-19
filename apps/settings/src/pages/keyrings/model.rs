//! Read-only snapshot of keyring metadata (no connection, no pixels); secrets are never stored here
//! so copies, comparisons, and Point at... cannot leak them.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    /// Where the keyring keeps it. Never shown; it is how the window says
    /// which item it means.
    pub path: String,
    pub label: String,
    /// The key and value pairs this item is looked up by, in the keyring's own
    /// order.
    pub attributes: Vec<(String, String)>,
    /// When it was first put there, and when it last changed, as seconds since
    /// the epoch. Zero means the keyring stated none.
    pub created: i64,
    pub modified: i64,
}

impl Item {
    #[must_use]
    pub fn shown_label(&self) -> &str {
        if self.label.is_empty() {
            crate::service_locale::text(UNNAMED_ITEM)
        } else {
            &self.label
        }
    }
}

pub const UNNAMED_ITEM: &str = "Unnamed item";
pub const UNNAMED_KEYRING: &str = "Unnamed keyring";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keyring {
    pub path: String,
    pub label: String,
    pub locked: bool,
    /// What is in it — only ever filled in for the keyring being looked at.
    pub items: Vec<Item>,
    /// Whether [`Self::items`] was really read. An empty keyring and one
    /// nobody has opened look the same in a list of nothing, and the window
    /// says two different things about them.
    pub items_read: bool,
}

impl Keyring {
    #[must_use]
    pub fn shown_label(&self) -> &str {
        if self.label.is_empty() {
            crate::service_locale::text(UNNAMED_KEYRING)
        } else {
            &self.label
        }
    }

    #[must_use]
    pub fn state_line(&self, default: bool) -> String {
        match (self.locked, default) {
            (true, true) => crate::service_locale::text("Locked · opened by default").to_owned(),
            (true, false) => crate::service_locale::text("Locked").to_owned(),
            (false, true) => crate::service_locale::text("Opened by default").to_owned(),
            (false, false) => self.count_line(),
        }
    }

    fn count_line(&self) -> String {
        if !self.items_read {
            return crate::service_locale::text("Unlocked").to_owned();
        }
        match self.items.len() {
            0 => crate::service_locale::text("Nothing in it yet").to_owned(),
            1 => crate::service_locale::plural("keyring.item.count", 1, &[("count", "1")]),
            many => crate::service_locale::plural(
                "keyring.item.count",
                many as u64,
                &[("count", &seeddesk_app_services::regional::integer(many))],
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    pub keyrings: Vec<Keyring>,
    pub default: Option<String>,
}

impl Contents {
    #[must_use]
    pub fn is_default(&self, path: &str) -> bool {
        self.default.as_deref() == Some(path)
    }

    #[must_use]
    pub fn keyring(&self, at: usize) -> Option<&Keyring> {
        self.keyrings.get(at)
    }

    #[must_use]
    pub fn position(&self, path: &str) -> Option<usize> {
        self.keyrings.iter().position(|one| one.path == path)
    }

    #[must_use]
    pub fn item(&self, keyring: usize, item: usize) -> Option<&Item> {
        self.keyrings.get(keyring)?.items.get(item)
    }
}

#[cfg(test)]
mod tests {
    use super::{Contents, Item, Keyring, UNNAMED_ITEM, UNNAMED_KEYRING};

    fn keyring(label: &str, locked: bool, items: usize) -> Keyring {
        Keyring {
            path: format!("/org/freedesktop/secrets/collection/{label}"),
            label: label.to_owned(),
            locked,
            items: (0..items)
                .map(|at| Item {
                    path: format!("/org/freedesktop/secrets/collection/{label}/{at}"),
                    label: format!("Item {at}"),
                    ..Item::default()
                })
                .collect(),
            items_read: !locked,
        }
    }

    /// Something with no name of its own is still called something, because a
    /// row with nothing written on it is a row nobody can press on purpose.
    #[test]
    fn a_nameless_keyring_and_item_are_still_named() {
        assert_eq!(Item::default().shown_label(), UNNAMED_ITEM);
        assert_eq!(Keyring::default().shown_label(), UNNAMED_KEYRING);
        assert_eq!(keyring("Login", false, 0).shown_label(), "Login");
    }

    #[test]
    fn the_line_under_a_keyring_says_whether_it_is_shut_and_whether_it_is_the_default() {
        assert_eq!(keyring("a", true, 0).state_line(false), "Locked");
        assert_eq!(
            keyring("a", true, 0).state_line(true),
            "Locked · opened by default"
        );
        assert_eq!(keyring("a", false, 2).state_line(true), "Opened by default");
        assert_eq!(
            keyring("a", false, 0).state_line(false),
            "Nothing in it yet"
        );
        assert_eq!(keyring("a", false, 1).state_line(false), "One item");
        assert_eq!(keyring("a", false, 7).state_line(false), "7 items");

        // A keyring nobody has opened does not claim to be empty.
        let unread = Keyring {
            items_read: false,
            ..keyring("a", false, 0)
        };
        assert_eq!(unread.state_line(false), "Unlocked");
    }

    #[test]
    fn a_keyring_is_found_again_by_the_path_it_keeps() {
        let contents = Contents {
            keyrings: vec![keyring("login", false, 2), keyring("backups", true, 0)],
            default: Some("/org/freedesktop/secrets/collection/login".to_owned()),
        };
        assert_eq!(
            contents.position("/org/freedesktop/secrets/collection/backups"),
            Some(1)
        );
        assert_eq!(contents.position("/nowhere"), None);
        assert!(contents.is_default("/org/freedesktop/secrets/collection/login"));
        assert!(!contents.is_default("/org/freedesktop/secrets/collection/backups"));
        assert_eq!(contents.keyring(0).map(Keyring::shown_label), Some("login"));
        assert_eq!(contents.item(0, 1).map(Item::shown_label), Some("Item 1"));
        assert_eq!(contents.item(1, 0), None);
        assert_eq!(contents.item(9, 0), None);
    }
}
