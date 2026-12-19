//! The looks of dialogs (`theme::mutator::dialogs`).

use super::{card_edged, color, corners, mutator, role};
use crate::Color;
use seeddesk_ui::appearance::skin::{Corners, Look};
use seeddesk_ui::appearance::theme;

pub fn picker_tile(ring: Option<Color>) -> Look {
    let tile = mutator().corners(corners(theme::with(|theme| {
        theme.shape.mutator.dialogs.picker_tile
    })));
    match ring {
        Some(ring) => tile
            .rest(role(|palette| palette.dialogs.picker_tile_highlight))
            .edge(2, color(ring)),
        None => tile.rest(role(|palette| palette.dialogs.picker_tile)),
    }
}

pub fn archive_card() -> Look {
    card_edged(role(|palette| palette.dialogs.archive_edge))
}

pub fn archive_answer(archive: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if archive {
                palette.dialogs.archive_confirm
            } else {
                palette.dialogs.archive_keep
            }
        }))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.archive_button
        })))
}

pub fn new_app_create() -> Look {
    mutator()
        .rest(role(|palette| palette.dialogs.new_app_create))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.new_app_create
        })))
}

/// A New App field's well, and the location box drawn as one: a field's
/// fill inside a one-pixel edge, in the focus colour while the keyboard is
/// in it.
pub fn new_app_field(focused: bool) -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .edge(
            1,
            role(|palette| {
                if focused {
                    palette.dialogs.field_focus_edge
                } else {
                    palette.dialogs.field_edge
                }
            }),
        )
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.new_app_field
        })))
}

/// New App interactive-session checkbox look; carries no mark because the form draws its checkmark
/// character itself.
pub fn new_app_checkbox(checked: bool, focused: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if checked {
                palette.dialogs.new_app_checkbox_checked
            } else {
                palette.dialogs.new_app_checkbox
            }
        }))
        .edge(
            1,
            role(|palette| {
                if focused {
                    palette.dialogs.new_app_checkbox_focus
                } else {
                    palette.dialogs.new_app_checkbox_edge
                }
            }),
        )
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.new_app_checkbox
        })))
}

/// Selection, focus-ring foot edge (where the selection band cannot stand apart), and
/// dialog-specific caret mark for New App and template message fields.
pub fn field_marks() -> Look {
    mutator()
        .selected(role(|palette| palette.window.selection))
        .edge(1, role(|palette| palette.window.focus_ring))
        .mark(role(|palette| palette.dialogs.field_caret))
}

pub fn template_row() -> Look {
    mutator()
        .rest(role(|palette| palette.dialogs.template_row))
        .selected(role(|palette| palette.dialogs.template_row_selected))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.template_row
        })))
}

pub fn template_delete() -> Look {
    mutator()
        .rest(role(|palette| palette.dialogs.template_delete))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.template_delete
        })))
}

fn template_button_corners() -> Corners {
    corners(theme::with(|theme| {
        theme.shape.mutator.dialogs.template_button
    }))
}

pub fn template_button() -> Look {
    mutator()
        .rest(role(|palette| palette.dialogs.template_button))
        .corners(template_button_corners())
}

pub fn template_save() -> Look {
    mutator()
        .rest(role(|palette| palette.dialogs.template_save))
        .corners(template_button_corners())
}

pub fn template_name_field() -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.template_name_field
        })))
}

pub fn template_message(writing: bool) -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .edge(
            1,
            role(|palette| {
                if writing {
                    palette.dialogs.field_focus_edge
                } else {
                    palette.dialogs.field_edge
                }
            }),
        )
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.dialogs.template_message
        })))
}
