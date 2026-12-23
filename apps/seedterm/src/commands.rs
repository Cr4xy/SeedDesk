//! Window commands; terminal byte encoding remains independent of the table.
use crate::keys::{Key, Modifiers};
use seeddesk_app_drawing::icon::Common;
use seeddesk_app_widgets::{
    commands::{Command, Shortcut, Table},
    keys::{Key as Named, KeyPress},
};
// Backend action identities. The GUI owner adds their deliberate controls.
pub const RESET_DISPLAY: u32 = 50;
pub const HOLD_OUTPUT: u32 = 51;
pub const INSERT_FILENAMES: u32 = 52;
pub const KEEP_OPEN: u32 = 40;
pub const CLOSE_CONFIRMED: u32 = 41;
pub fn confirmation() -> Table<u32> {
    Table::new([
        Command::new(KEEP_OPEN, crate::layout::answers()[0].label, Common::Close)
            .shortcut(Shortcut::named(Named::Escape).any_modifiers()),
        Command::new(
            CLOSE_CONFIRMED,
            crate::layout::answers()[1].label,
            Common::Delete,
        )
        .shortcut(Shortcut::named(Named::Enter).any_modifiers()),
    ])
}
pub fn definitions() -> Table<u32> {
    Table::new([
        Command::new(1, crate::locale::text("New tab"), Common::New)
            .shortcut(Shortcut::letter('t').ctrl())
            .shortcut(Shortcut::letter('t').ctrl().shift()),
        Command::new(2, crate::locale::text("Close tab"), Common::Close)
            .shortcut(Shortcut::letter('w').ctrl())
            .shortcut(Shortcut::letter('w').ctrl().shift()),
        Command::new(3, crate::locale::text("Copy selection"), Common::Copy)
            .shortcut(Shortcut::letter('c').ctrl().shift()),
        Command::new(4, crate::locale::text("Paste"), Common::Paste)
            .shortcut(Shortcut::letter('v').ctrl().shift()),
        Command::new(5, crate::locale::text("Find"), Common::Open)
            .shortcut(Shortcut::letter('f').ctrl().shift()),
        Command::new(6, crate::locale::text("Zoom in"), Common::Plus)
            .shortcut(Shortcut::named(Named::Plus).ctrl())
            .shortcut(Shortcut::named(Named::Plus).ctrl().shift()),
        Command::new(7, crate::locale::text("Zoom out"), Common::Minus)
            .shortcut(Shortcut::named(Named::Minus).ctrl())
            .shortcut(Shortcut::named(Named::Minus).ctrl().shift()),
        Command::new(8, crate::locale::text("Default text size"), Common::Grip)
            .shortcut(Shortcut::letter('0').ctrl())
            .shortcut(Shortcut::letter('0').ctrl().shift()),
        Command::new(9, crate::locale::text("Next tab"), Common::ChevronRight)
            .shortcut(Shortcut::named(Named::Tab).ctrl())
            .shortcut(Shortcut::named(Named::PageDown).ctrl())
            .shortcut(Shortcut::named(Named::PageDown).ctrl().shift()),
        Command::new(10, crate::locale::text("Previous tab"), Common::ChevronLeft)
            .shortcut(Shortcut::named(Named::Tab).ctrl().shift())
            .shortcut(Shortcut::named(Named::PageUp).ctrl())
            .shortcut(Shortcut::named(Named::PageUp).ctrl().shift()),
        Command::new(11, crate::locale::text("New window"), Common::New)
            .shortcut(Shortcut::letter('n').ctrl().shift()),
    ])
}
pub fn press(key: Key, modifiers: Modifiers, typed: Option<&str>) -> (KeyPress, u32) {
    let symbol = match key {
        Key::Tab => 0xff09,
        Key::Enter => 0xff0d,
        Key::KeypadEnter => 0xff8d,
        Key::Backspace => 0xff08,
        Key::Escape => 0xff1b,
        Key::Home => 0xff50,
        Key::End => 0xff57,
        Key::Left => 0xff51,
        Key::Up => 0xff52,
        Key::Right => 0xff53,
        Key::Down => 0xff54,
        Key::Function(n) => 0xffbd + u32::from(n),
        Key::PageUp => 0xff55,
        Key::PageDown => 0xff56,
        // The keysym a keyboard sends for the character, never the scalar
        // itself: above Latin-1 a keysym is the scalar with `0x0100_0000`
        // added, and the bare scalars of fullwidth punctuation such as U+FF0D
        // and U+FF1B are the keysyms of Return and Escape.
        Key::Character => Named::Character.keysym(typed),
        Key::Insert => 0xff63,
        Key::Delete => 0xffff,
    };
    (KeyPress::read(symbol, typed, modifiers), symbol)
}
