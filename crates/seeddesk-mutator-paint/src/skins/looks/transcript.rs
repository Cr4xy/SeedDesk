//! The looks of transcript (`theme::mutator::transcript`).

use super::{color, corners, mutator, outlined, plate, role};
use crate::{Color, CODE_COPY_OUTLINE, TRANSCRIPT_JUMP_OUTLINE};
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

pub fn small_control(face: Color) -> Look {
    plate(
        face,
        theme::with(|theme| theme.shape.mutator.transcript.small_control),
    )
}

pub fn find_field(face: Color) -> Look {
    plate(
        face,
        theme::with(|theme| theme.shape.mutator.transcript.find_control),
    )
}

pub fn find_button(face: Color) -> Look {
    plate(
        face,
        theme::with(|theme| theme.shape.mutator.transcript.find_control),
    )
}

pub fn code_copy(face: Color, edge: Color, radius: i32) -> Look {
    outlined(face, edge, CODE_COPY_OUTLINE, radius)
}

pub fn jump(face: Color, edge: Color, radius: i32) -> Look {
    outlined(face, edge, TRANSCRIPT_JUMP_OUTLINE, radius)
}

pub fn use_template(radius: i32) -> Look {
    mutator()
        .rest(role(|palette| palette.transcript.use_template))
        .corners(corners(radius))
}

pub fn open_message(radius: i32) -> Look {
    mutator()
        .rest(role(|palette| palette.transcript.open_message))
        .corners(corners(radius))
}

pub fn save_template(radius: i32) -> Look {
    mutator()
        .rest(role(|palette| palette.transcript.save_template))
        .corners(corners(radius))
}

pub fn delete_queued(face: Color, radius: i32) -> Look {
    plate(face, radius)
}

pub fn handover(accent: Color, speaking: bool, offered: bool) -> Look {
    let radius = theme::with(|theme| theme.shape.mutator.transcript.handover_tile);
    if speaking {
        let ring = if offered {
            color(crate::themed_focus_or(accent))
        } else {
            role(|palette| palette.transcript.handover_holder_ring_dimmed)
        };
        mutator()
            .rest(role(|palette| palette.transcript.handover_holder_tile))
            .edge(2, ring)
            .corners(corners(radius))
    } else {
        mutator()
            .rest(role(|palette| {
                if offered {
                    palette.transcript.handover_tile
                } else {
                    palette.transcript.handover_tile_dimmed
                }
            }))
            .corners(corners(radius))
    }
}
