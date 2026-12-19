//! Command declarations for the shared view's keyboard policy.
use super::{Command, Shortcut, Table};
use crate::{
    icon::{CommandIcon, Common},
    keys::Key,
    zoom_pan,
};

/// Shared zoom actions, optionally also on keys without Control.
pub fn zoom_commands(plain: bool) -> Table<zoom_pan::Command> {
    Table::new(
        [
            (
                zoom_pan::Command::ZoomIn,
                crate::localization::text("Zoom in"),
                Common::Plus,
                Key::Plus,
            ),
            (
                zoom_pan::Command::ZoomOut,
                crate::localization::text("Zoom out"),
                Common::Minus,
                Key::Minus,
            ),
            (
                zoom_pan::Command::ActualSize,
                crate::localization::text("Actual size"),
                Common::Command(CommandIcon::ZoomIn),
                Key::Character,
            ),
            (
                zoom_pan::Command::Fit,
                crate::localization::text("Fit view"),
                Common::Command(CommandIcon::ZoomOut),
                Key::Character,
            ),
        ]
        .map(|(action, name, icon, key)| {
            let key = match action {
                zoom_pan::Command::ActualSize => Shortcut::letter('0'),
                zoom_pan::Command::Fit => Shortcut::letter('9'),
                _ => Shortcut::named(key),
            };
            let mut entry = Command::new(action, name, icon)
                .group(crate::localization::text("View"))
                .shortcut(key.ctrl())
                .shortcut(key.ctrl().shift());
            if plain {
                entry = entry.shortcut(key).shortcut(key.shift());
            }
            entry
        }),
    )
}
