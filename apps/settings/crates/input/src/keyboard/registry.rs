//! Every keyboard layout this machine has, read from the machine itself.
//!
//! X11's rules directory carries one plain list of every layout and every
//! variant of one, and it is the same list libxkbcommon resolves an include
//! out of — so what is offered here is exactly what the compositor can be
//! asked to compile. Nothing about the set is compiled into this window: a
//! machine whose layout data is newer offers the layouts that came with it.
//!
//! The file's shape is a run of sections, each opened by a `!` line:
//!
//! ```text
//! ! layout
//!   de              German
//! ! variant
//!   nodeadkeys      de: German (no dead keys)
//! ! option
//!   grp:alt_shift_toggle  Alt+Shift
//! ```

use std::fs;

/// Where the machine keeps the list. The same directory libxkbcommon searches,
/// and the rules the desktop declares.
const REGISTRY_PATH: &str = "/usr/share/X11/xkb/rules/evdev.lst";

/// Per-section cap against malformed files consuming unbounded memory (real evdev.lst holds ~100
/// layouts and ~500 variants).
const MAX_ENTRIES: usize = 4096;

/// The longest a name or a description may be. Everything in the real file is
/// a few words.
const MAX_NAME_BYTES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub layout: String,
    /// The variant's short name, or empty for the layout itself.
    pub variant: String,
    pub name: String,
}

impl Choice {
    /// How this keyboard is written where XKB expects one: `de` or
    /// `de(nodeadkeys)`.
    #[must_use]
    pub fn code(&self) -> String {
        if self.variant.is_empty() {
            self.layout.clone()
        } else {
            format!("{}({})", self.layout, self.variant)
        }
    }

    /// What a search is matched against, most telling first: the name, the
    /// layout name, and the variant name.
    #[must_use]
    pub fn searched_by(&self) -> [&str; 3] {
        [&self.name, &self.layout, &self.variant]
    }

    fn new(layout: &str, variant: &str, name: &str) -> Self {
        Self {
            layout: layout.to_owned(),
            variant: variant.to_owned(),
            name: name.to_owned(),
        }
    }
}

/// Everything the Layouts tab offers, out of one reading of evdev.lst.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    /// Every layout and variant this machine has, layouts first and each
    /// layout's variants after it, so a list read top to bottom reads as
    /// families.
    pub choices: Vec<Choice>,
    /// Layout-switching options (grp: only), omitting unrelated XKB options.
    pub switches: Vec<KeyOption>,
    /// Compose key options, excluding -altgr third-level variants.
    pub compose_keys: Vec<KeyOption>,
}

/// Read the machine's list; empty where it cannot be read.
#[must_use]
pub fn read() -> Registry {
    fs::read_to_string(REGISTRY_PATH)
        .map(|contents| Registry {
            choices: parse(&contents),
            switches: parse_switches(&contents),
            compose_keys: parse_compose_keys(&contents),
        })
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyOption {
    /// The XKB option, or empty for none at all.
    pub option: String,
    pub name: String,
}

/// Built-in switching options shown before evdev.lst loads or when it is unreadable.
/// Uses concise key-press labels instead of evdev.lst's verbose descriptions.
pub const COMMON_SWITCHES: [(&str, &str); 5] = [
    ("", "Nothing"),
    ("grp:alt_shift_toggle", "Alt+Shift"),
    ("grp:ctrl_shift_toggle", "Ctrl+Shift"),
    ("grp:win_space_toggle", "Super+Space"),
    ("grp:caps_toggle", "Caps Lock"),
];

/// Built-in Compose keys shown before evdev.lst loads or when unreadable, renaming "Win" to Super.
/// Menu precedes Right Alt so stepping through options does not unintentionally steal AltGr.
pub const COMMON_COMPOSE_KEYS: [(&str, &str); 9] = [
    ("", "Nothing"),
    ("compose:menu", "Menu"),
    ("compose:ralt", "Right Alt"),
    ("compose:caps", "Caps Lock"),
    ("compose:rctrl", "Right Ctrl"),
    ("compose:rwin", "Right Super"),
    ("compose:lwin", "Left Super"),
    ("compose:sclk", "Scroll Lock"),
    ("compose:prsc", "PrtSc"),
];

fn parse_switches(contents: &str) -> Vec<KeyOption> {
    // Only the toggles: `grp` on its own is the section's own heading, and
    // `grp:switch` and its neighbours are held rather than toggled, which is a
    // different thing to offer.
    parse_options(contents, &COMMON_SWITCHES, |code| {
        code.starts_with("grp:") && code.ends_with("_toggle")
    })
}

fn parse_compose_keys(contents: &str) -> Vec<KeyOption> {
    parse_options(contents, &COMMON_COMPOSE_KEYS, |code| {
        code.starts_with("compose:") && !code.ends_with("-altgr")
    })
}

/// The options `common` names first, then every other option of the file's
/// option section that `offered` accepts, each once.
fn parse_options(
    contents: &str,
    common: &[(&str, &str)],
    offered: impl Fn(&str) -> bool,
) -> Vec<KeyOption> {
    let mut options = common
        .iter()
        .map(|(option, name)| KeyOption {
            option: (*option).to_owned(),
            name: (*name).to_owned(),
        })
        .collect::<Vec<_>>();
    for (code, description) in section(contents, "option") {
        if !offered(&code) || options.iter().any(|known| known.option == code) {
            continue;
        }
        options.push(KeyOption {
            option: code,
            name: description,
        });
    }
    options
}

/// Reports whether switch and compose claim the same specific key and cannot both be active.
/// Pair switches (e.g. Ctrl+Shift) still work via the opposite key and do not clash.
#[must_use]
pub fn clashes(switch: &str, compose: &str) -> bool {
    let Some(key) = compose.strip_prefix("compose:") else {
        return false;
    };
    let Some(switch) = switch.strip_prefix("grp:") else {
        return false;
    };
    // The names a switching option spells the key with: Right Alt is also
    // AltGr, `grp:toggle` and one of both Alts; a Ctrl or Super is also one
    // of both.
    let names: &[&str] = match key {
        "ralt" => &["ralt", "altgr", "alts"],
        "lctrl" | "rctrl" => &["ctrls"],
        _ => &[],
    };
    (key == "ralt" && switch == "toggle")
        || switch
            .split('_')
            .any(|part| part == key || names.contains(&part))
}

fn parse(contents: &str) -> Vec<Choice> {
    let layouts = section(contents, "layout");
    let variants = section(contents, "variant");
    let mut choices = Vec::new();
    for (code, name) in layouts {
        if choices.len() >= MAX_ENTRIES {
            break;
        }
        choices.push(Choice::new(&code, "", &name));
        for (variant, description) in variants.iter().filter(|(_, description)| {
            description
                .split_once(':')
                .is_some_and(|(layout, _)| layout == code)
        }) {
            if choices.len() >= MAX_ENTRIES {
                break;
            }
            let name = description
                .split_once(": ")
                .map_or(description.as_str(), |(_, name)| name);
            choices.push(Choice::new(&code, variant, name));
        }
    }
    choices
}

/// The `code    description` lines of one `! name` section.
fn section(contents: &str, name: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut inside = false;
    for line in contents.lines() {
        if let Some(heading) = line.strip_prefix('!') {
            inside = heading.trim() == name;
            continue;
        }
        if !inside || entries.len() >= MAX_ENTRIES {
            continue;
        }
        let line = line.trim();
        let Some((code, description)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let description = description.trim();
        if code.is_empty()
            || description.is_empty()
            || code.len() > MAX_NAME_BYTES
            || description.len() > MAX_NAME_BYTES
        {
            continue;
        }
        entries.push((code.to_owned(), description.to_owned()));
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_ui::search::Query;

    const SAMPLE: &str = "\
! model
  pc105           Generic 105-key PC
! layout
  de              German
  us              English (US)
! variant
  nodeadkeys      de: German (no dead keys)
  dvorak          us: English (Dvorak)
  intl            us: English (US, intl., with dead keys)
! option
  grp             Switching to another layout
  grp:alt_shift_toggle  Alt+Shift
  grp:menu_toggle Menu
  caps:swapescape Swap Esc and Caps Lock
  compose:ralt    Right Alt
  compose:ralt-altgr 3rd level of Right Alt
  compose:paus    Pause
";

    #[test]
    fn a_layout_is_offered_with_each_of_its_own_variants_after_it() {
        let choices = parse(SAMPLE);
        let codes = choices
            .iter()
            .map(Choice::code)
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(codes, "de de(nodeadkeys) us us(dvorak) us(intl)");
        assert_eq!(choices[1].name, "German (no dead keys)");
        assert_eq!(choices[0].name, "German");
    }

    #[test]
    fn a_variant_of_another_layout_never_lands_under_this_one() {
        let choices = parse(SAMPLE);
        let german = choices
            .iter()
            .filter(|choice| choice.layout == "de")
            .count();
        assert_eq!(german, 2, "German and its one variant, and nothing of US's");
    }

    #[test]
    fn a_search_matches_the_name_the_layout_and_the_variant() {
        let choices = parse(SAMPLE);
        let dvorak = choices
            .iter()
            .find(|choice| choice.code() == "us(dvorak)")
            .expect("the Dvorak variant");
        let finds = |typed: &str| Query::new(typed).matches_any(dvorak.searched_by());
        assert!(finds("dvorak"));
        assert!(finds("English"));
        assert!(finds("us"));
        assert!(finds("us english dvorak"));
        assert!(!finds("german"));
    }

    #[test]
    fn only_the_options_that_switch_layouts_are_offered() {
        let switches = parse_switches(SAMPLE);
        let options = switches
            .iter()
            .map(|switch| switch.option.as_str())
            .collect::<Vec<_>>();
        assert_eq!(options[0], "", "nothing at all is the first choice");
        assert!(options.contains(&"grp:alt_shift_toggle"));
        assert!(
            options.contains(&"grp:menu_toggle"),
            "a toggle this machine offers and this window did not know about"
        );
        assert!(
            !options.contains(&"caps:swapescape"),
            "an option about something else entirely"
        );
        assert!(
            !options.contains(&"grp"),
            "the section's own heading is not an option"
        );
        assert_eq!(
            options
                .iter()
                .filter(|option| **option == "grp:alt_shift_toggle")
                .count(),
            1,
            "one the window already knows about is not offered twice"
        );
    }

    #[test]
    fn a_file_this_cannot_read_offers_the_switches_this_window_knows() {
        assert!(parse("").is_empty());
        let switches = parse_switches("");
        assert_eq!(switches.len(), COMMON_SWITCHES.len());
        assert_eq!(parse_compose_keys("").len(), COMMON_COMPOSE_KEYS.len());
    }

    #[test]
    fn only_the_keys_compose_can_be_put_on_are_offered() {
        let keys = parse_compose_keys(SAMPLE);
        let options = keys
            .iter()
            .map(|key| key.option.as_str())
            .collect::<Vec<_>>();
        assert_eq!(options[0], "", "nothing at all is the first choice");
        assert_eq!(
            options.iter().filter(|o| **o == "compose:ralt").count(),
            1,
            "one the window already knows about is not offered twice"
        );
        assert_eq!(
            options.last(),
            Some(&"compose:paus"),
            "a key this machine offers and this window did not know about"
        );
        assert!(!options.contains(&"compose:ralt-altgr"), "a third level");
        assert!(!options.contains(&"grp:menu_toggle"), "a switching key");
        assert!(!options.contains(&"caps:swapescape"));
    }

    #[test]
    fn a_switch_clashes_with_compose_only_on_the_very_key_it_needs() {
        for (switch, compose) in [
            ("grp:caps_toggle", "compose:caps"),
            ("grp:shift_caps_toggle", "compose:caps"),
            ("grp:alt_caps_toggle", "compose:caps"),
            ("grp:menu_toggle", "compose:menu"),
            ("grp:toggle", "compose:ralt"),
            ("grp:alts_toggle", "compose:ralt"),
            ("grp:alt_altgr_toggle", "compose:ralt"),
            ("grp:ralt_rshift_toggle", "compose:ralt"),
            ("grp:ctrls_toggle", "compose:rctrl"),
            ("grp:lctrl_lwin_toggle", "compose:lwin"),
            ("grp:sclk_toggle", "compose:sclk"),
        ] {
            assert!(clashes(switch, compose), "{switch} needs {compose}'s key");
        }
        for (switch, compose) in [
            ("", "compose:caps"),
            ("grp:caps_toggle", ""),
            ("grp:alt_shift_toggle", "compose:ralt"),
            ("grp:ctrl_shift_toggle", "compose:rctrl"),
            ("grp:win_space_toggle", "compose:rwin"),
            ("grp:caps_toggle", "compose:menu"),
            ("grp:lalt_toggle", "compose:ralt"),
        ] {
            assert!(!clashes(switch, compose), "{switch} and {compose} agree");
        }
    }

    /// Tests against the real evdev.lst, which is guaranteed present in all build/gate sandboxes
    /// and runtime sessions.
    #[test]
    fn the_machines_own_registry_offers_the_layouts_it_ships() {
        let Registry {
            choices,
            switches,
            compose_keys,
        } = read();
        assert!(
            choices.len() > 100,
            "a machine with X11 keyboard data has hundreds of layouts, not {}",
            choices.len()
        );
        assert!(choices.iter().any(|choice| choice.code() == "de"));
        assert!(choices.iter().any(|choice| choice.code() == "us"));
        assert!(choices
            .iter()
            .any(|choice| choice.code() == "de(nodeadkeys)"));
        assert!(
            switches
                .iter()
                .any(|switch| switch.option == "grp:alt_shift_toggle"),
            "and the key that switches between two of them"
        );
        assert!(
            compose_keys.iter().any(|key| key.option == "compose:paus"),
            "and the keys Compose can be put on"
        );
    }
}
