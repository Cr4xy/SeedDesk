//! The looks of settings (`theme::mutator::settings`).

use super::{corners, mutator, role};
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

fn button_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.settings.button)
}

fn add_button_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.settings.add_button)
}

pub fn tab() -> Look {
    mutator()
        .rest(role(|palette| palette.settings.tab))
        .selected(role(|palette| palette.settings.tab_selected))
        .corners(corners(button_radius()))
}

pub fn default_target() -> Look {
    mutator()
        .rest(role(|palette| palette.button.plain))
        .selected(role(|palette| palette.settings.switch_on))
        .corners(corners(button_radius()))
}

/// The Build previews on demand check box, its tick written as text (no mark).
pub fn check_box() -> Look {
    mutator()
        .rest(role(|palette| palette.settings.checkbox_off))
        .selected(role(|palette| palette.settings.checkbox_on))
        .edge(1, role(|palette| palette.settings.checkbox_edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.settings.checkbox
        })))
}

pub fn remove() -> Look {
    mutator()
        .rest(role(|palette| palette.button.plain))
        .corners(corners(button_radius()))
}

pub fn add() -> Look {
    mutator()
        .rest(role(|palette| palette.button.action))
        .corners(corners(add_button_radius()))
}

pub fn export() -> Look {
    mutator()
        .rest(role(|palette| palette.button.action))
        .disabled(role(|palette| palette.settings.export_busy))
        .corners(corners(add_button_radius()))
}

pub fn show_in_file_explorer() -> Look {
    mutator()
        .rest(role(|palette| palette.button.plain))
        .corners(corners(add_button_radius()))
}

pub fn provider() -> Look {
    mutator()
        .rest(role(|palette| palette.button.action))
        .disabled(role(|palette| palette.settings.provider_button_disabled))
        .corners(corners(button_radius()))
}

pub fn save() -> Look {
    mutator()
        .rest(role(|palette| palette.button.action))
        .corners(corners(button_radius()))
}

pub fn account() -> Look {
    mutator()
        .rest(role(|palette| palette.button.action))
        .disabled(role(|palette| palette.button.disabled))
        .corners(corners(button_radius()))
}

pub fn server(active: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if active {
                palette.button.action
            } else {
                palette.button.plain
            }
        }))
        .disabled(role(|palette| palette.settings.server_button_disabled))
        .corners(corners(button_radius()))
}

pub fn field() -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.settings.field
        })))
}

pub fn provider_path() -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .corners(corners(button_radius()))
}
