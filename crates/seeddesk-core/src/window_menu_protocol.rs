//! What both ends of `seeddesk-window-menu-v1` agree on beyond its wire form:
//! the bounds of what a client may offer in the menu the bar opens for its
//! window.
//!
//! The protocol itself is `protocols/seeddesk-window-menu-v1.xml`, which is
//! also where its contract is written down. Both of its bindings are generated
//! from that file: the broker's on its native side, and the one a SeedDesk
//! application that contributes entries uses in the crate of protocol clients.
//!
//! The desktop generation depends on neither side. It reads the entries the
//! broker put in its state and returns the entry it wants activated, exactly
//! as it does for every other window-scoped decision, so which entries a menu
//! shows and what picking one does stay generation policy.

/// Max entries one window may contribute. Desktop entries sit below window entries, and 8 keeps a
/// bar-anchored panel from becoming a screen-height column.
pub const MAX_WINDOW_MENU_ENTRIES: usize = 8;

/// Max label length in chars. Rows are sized by the desktop rather than the longest label, so
/// anything past this cannot be drawn.
pub const MAX_WINDOW_MENU_LABEL_CHARS: usize = 48;

#[must_use]
pub fn valid_window_menu_label(label: &str) -> bool {
    !label.is_empty()
        && label.chars().count() <= MAX_WINDOW_MENU_LABEL_CHARS
        && !label.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::{valid_window_menu_label, MAX_WINDOW_MENU_LABEL_CHARS};

    #[test]
    fn a_label_must_say_something_drawable() {
        assert!(valid_window_menu_label("New chat"));
        assert!(!valid_window_menu_label(""));
        assert!(!valid_window_menu_label("New\nchat"));
        assert!(!valid_window_menu_label("New\tchat"));
    }

    #[test]
    fn a_label_is_measured_in_characters_rather_than_bytes() {
        let widest = "ä".repeat(MAX_WINDOW_MENU_LABEL_CHARS);
        assert!(widest.len() > MAX_WINDOW_MENU_LABEL_CHARS);
        assert!(valid_window_menu_label(&widest));
        assert!(!valid_window_menu_label(
            &"ä".repeat(MAX_WINDOW_MENU_LABEL_CHARS + 1)
        ));
    }
}
