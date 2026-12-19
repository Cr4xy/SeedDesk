//! Reads the compositor's live compiled seat keymap to show true active layouts rather than
//! requested state.
//! Uses libxkbcommon—the same library that compiled it—instead of scraping text names.

use xkbcommon::xkb;

/// The most groups a keymap can hold, which is XKB's own limit.
pub const MAX_GROUPS: usize = 4;

/// The layouts one compiled keymap carries, in the order the session switches
/// through them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Live {
    /// Each group's name, as the layout data itself spells it: `German (no
    /// dead keys)`.
    pub groups: Vec<String>,
    pub active: usize,
    /// Whether Right Alt is AltGr on any of them, so that putting Compose on
    /// it takes away the characters AltGr types.
    pub right_alt_is_altgr: bool,
}

impl Live {
    #[must_use]
    pub fn typing_now(&self) -> Option<&str> {
        self.groups.get(self.active).map(String::as_str)
    }
}

/// Parses a compiled compositor keymap; returns empty Live if compilation fails rather than
/// guessing names.
/// Also extracts whether Right Alt acts as AltGr, leaving active at 0 for the seat to supply.
#[must_use]
pub fn read(keymap: &str) -> Live {
    // libxkbcommon takes a C string, so reject inputs with interior NUL bytes instead of
    // truncating.
    if keymap.contains('\0') {
        return Live::default();
    }
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let Some(keymap) = xkb::Keymap::new_from_string(
        &context,
        keymap.to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    ) else {
        return Live::default();
    };
    let groups = (0..keymap.num_layouts())
        .take(MAX_GROUPS)
        .map(|group| keymap.layout_get_name(group).to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    let right_alt_is_altgr = keymap.key_by_name("RALT").is_some_and(|key| {
        (0..keymap.num_layouts_for_key(key)).any(|group| {
            keymap
                .key_get_syms_by_level(key, group, 0)
                .iter()
                .any(|symbol| symbol.raw() == xkb::keysyms::KEY_ISO_Level3_Shift)
        })
    });
    Live {
        groups,
        active: 0,
        right_alt_is_altgr,
    }
}

/// Pre-validates an XKB layout with libxkbcommon using the same rules/data as the compositor.
/// Rejects uncompilable combos in the UI where errors can be shown, instead of failing in the
/// broker.
#[must_use]
pub fn compiles(rules: &str, model: &str, layout: &str, variant: &str, options: &str) -> bool {
    if [rules, model, layout, variant, options]
        .iter()
        .any(|value| value.contains('\0'))
    {
        return false;
    }
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        rules,
        model,
        layout,
        variant,
        Some(options.to_owned()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn compiled(layout: &str, variant: &str) -> String {
        crate::keyboard::fixture::keymap_full(layout, variant, "")
    }

    #[test]
    fn one_layout_is_read_out_of_the_keymap_that_carries_it() {
        assert_eq!(
            read(&compiled("de", "nodeadkeys")).groups,
            ["German (no dead keys)"]
        );
        assert_eq!(read(&compiled("us", "")).groups, ["English (US)"]);
    }

    #[test]
    fn every_layout_of_a_keymap_with_several_is_read_in_its_own_order() {
        let groups = read(&compiled("de,us", ",")).groups;
        assert_eq!(groups, ["German", "English (US)"]);
        let reversed = read(&compiled("us,de", ",")).groups;
        assert_eq!(reversed, ["English (US)", "German"]);
    }

    #[test]
    fn right_alt_is_known_as_altgr_on_the_layouts_that_make_it_one() {
        assert!(!read(&compiled("us", "")).right_alt_is_altgr);
        assert!(read(&compiled("de", "")).right_alt_is_altgr);
        assert!(
            read(&compiled("us,de", ",")).right_alt_is_altgr,
            "AltGr on any layout in use"
        );
        assert!(!read("").right_alt_is_altgr);
    }

    #[test]
    fn a_keymap_this_cannot_read_names_no_layout_at_all() {
        assert!(read("").groups.is_empty());
        assert!(read("xkb_keymap { not a keymap };").groups.is_empty());
        assert!(read("xkb_keymap {\0};").groups.is_empty());
    }

    #[test]
    fn the_layout_typed_in_is_the_one_the_group_names() {
        let live = Live {
            groups: vec!["German".to_owned(), "English (US)".to_owned()],
            active: 1,
            right_alt_is_altgr: true,
        };
        assert_eq!(live.typing_now(), Some("English (US)"));
        let past_the_end = Live {
            groups: vec!["German".to_owned()],
            active: 3,
            right_alt_is_altgr: true,
        };
        assert_eq!(
            past_the_end.typing_now(),
            None,
            "a group the keymap does not have is not a layout to name"
        );
        assert_eq!(Live::default().typing_now(), None);
    }

    #[test]
    fn a_keyboard_this_machine_cannot_build_is_known_before_anybody_is_asked_to_type_on_it() {
        assert!(compiles("evdev", "pc105", "de", "nodeadkeys", ""));
        assert!(compiles(
            "evdev",
            "pc105",
            "de,us",
            ",",
            "grp:alt_shift_toggle"
        ));
        assert!(!compiles("evdev", "pc105", "nosuchlayout", "", ""));
        assert!(!compiles("evdev", "pc105", "de", "nosuchvariant", ""));
    }
}
