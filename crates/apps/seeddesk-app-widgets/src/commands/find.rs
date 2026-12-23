//! Command metadata for the shared find bar, using its own configured key policy.
use super::{Command, KeyName, Shortcut, Table};
use crate::find_bar::{Asked, FindBar, Part, Replacing, Toggle, Toward};
use crate::icon::Common;
use crate::keys::Key;
use seeddesk_ui::TextFieldModifiers;

pub const FIND_COMMAND_START: u32 = 0xfffd_0000; // theme-ratchet: content

pub const fn find_id(asked: Asked) -> u32 {
    FIND_COMMAND_START
        + match asked {
            Asked::Open => 0,
            Asked::Step(Toward::Earlier) => 1,
            Asked::Step(Toward::Later) => 2,
            Asked::Toggle(Toggle::MatchCase) => 3,
            Asked::Toggle(Toggle::WholeWord) => 4,
            Asked::Close => 5,
            Asked::Leave => 6,
            Asked::Replacing(Replacing::One) => 7,
            Asked::Replacing(Replacing::All) => 8,
            Asked::Replacing(Replacing::Scope) => 9,
            Asked::Replacing(Replacing::SwitchBox) => 10,
        }
}

pub fn find_action(action: u32) -> Option<Asked> {
    Some(match action.checked_sub(FIND_COMMAND_START)? {
        0 => Asked::Open,
        1 => Asked::Step(Toward::Earlier),
        2 => Asked::Step(Toward::Later),
        3 => Asked::Toggle(Toggle::MatchCase),
        4 => Asked::Toggle(Toggle::WholeWord),
        5 => Asked::Close,
        6 => Asked::Leave,
        7 => Asked::Replacing(Replacing::One),
        8 => Asked::Replacing(Replacing::All),
        9 => Asked::Replacing(Replacing::Scope),
        10 => Asked::Replacing(Replacing::SwitchBox),
        _ => return None,
    })
}

/// The current actions and keys of `bar`. Its own policy decides which
/// aliases apply, including a terminal's direction and ownership of F3.
pub fn find_commands(bar: &FindBar, name: &str) -> Table<Asked> {
    let mut table = Table::new([
        Command::new(Asked::Open, name, Common::Search),
        Command::new(
            Asked::Step(Toward::Earlier),
            crate::localization::text("Find previous"),
            Common::ChevronUp,
        )
        .enabled(!bar.is_open() || bar.enabled(Part::Earlier)),
        Command::new(
            Asked::Step(Toward::Later),
            crate::localization::text("Find next"),
            Common::ChevronDown,
        )
        .enabled(!bar.is_open() || bar.enabled(Part::Later)),
        Command::new(
            Asked::Toggle(Toggle::MatchCase),
            crate::localization::text("Match case"),
            Common::Grip,
        )
        .enabled(bar.is_open() && bar.enabled(Part::MatchCase))
        .checked(bar.options().match_case),
        Command::new(
            Asked::Toggle(Toggle::WholeWord),
            crate::localization::text("Whole word"),
            Common::Grip,
        )
        .enabled(bar.is_open() && bar.enabled(Part::WholeWord))
        .checked(bar.options().whole_word),
        Command::new(
            Asked::Close,
            crate::localization::text("Close find bar"),
            Common::Close,
        )
        .enabled(bar.is_open()),
        Command::new(
            Asked::Leave,
            crate::localization::text("Return to text"),
            Common::Open,
        )
        .enabled(bar.has_keys()),
    ]);
    if bar.replace_is_open() {
        let entry = |asked, label, icon| {
            Command::new(
                Asked::Replacing(asked),
                crate::localization::text(label),
                icon,
            )
        };
        table.commands.extend([
            entry(Replacing::One, "Replace", Common::Search).enabled(bar.enabled(Part::ReplaceOne)),
            entry(Replacing::All, "Replace all", Common::Search)
                .enabled(bar.enabled(Part::ReplaceAll)),
            entry(
                Replacing::Scope,
                "Replace only in the selection",
                Common::Grip,
            )
            .enabled(bar.enabled(Part::ReplaceScope))
            .checked(bar.checked(Part::ReplaceScope) == Some(true)),
            entry(
                Replacing::SwitchBox,
                "Switch between Find and Replace",
                Common::Grip,
            )
            .enabled(bar.has_keys()),
        ]);
    }
    let candidates = [
        Shortcut::letter('f').ctrl(),
        Shortcut::letter('f').ctrl().shift(),
        Shortcut::function(3),
        Shortcut::function(3).shift(),
        Shortcut::named(Key::Enter),
        Shortcut::named(Key::Enter).shift(),
        Shortcut::named(Key::Enter).ctrl().alt(),
        Shortcut::named(Key::Up),
        Shortcut::named(Key::Up).shift(),
        Shortcut::named(Key::Down),
        Shortcut::named(Key::Down).shift(),
        Shortcut::named(Key::Tab),
        Shortcut::named(Key::Tab).shift(),
        Shortcut::named(Key::Escape),
        Shortcut::named(Key::Escape).shift(),
    ];
    for shortcut in candidates {
        let keysym = match shortcut.key {
            KeyName::Letter(letter) => letter as u32,
            KeyName::Named(key) => key.keysym(None),
            KeyName::Function(number) => 0xffbd + u32::from(number),
        };
        let modifiers = TextFieldModifiers {
            control: shortcut.control,
            shift: shortcut.shift,
            alt: shortcut.alt,
            logo: shortcut.logo,
        };
        if let Some(asked) = bar.asked(keysym, modifiers) {
            if let Some(entry) = table
                .commands
                .iter_mut()
                .find(|entry| entry.action == asked)
            {
                entry.shortcuts.push(shortcut);
            }
        }
    }
    for entry in &mut table.commands {
        entry.group = name.to_owned();
    }
    table
}
