//! The looks of overlays (`theme::mutator::overlays`).

use super::{card_edged, corners, mutator, plate, role};
use crate::Color;
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

pub fn diagnostic_card() -> Look {
    card_edged(role(|palette| palette.overlays.diagnostic_edge))
}

pub fn prepare_chat_card() -> Look {
    card_edged(role(|palette| palette.overlays.prepare_chat_edge))
}

pub fn consent_button(face: Color) -> Look {
    plate(
        face,
        theme::with(|theme| theme.shape.mutator.overlays.consent_button),
    )
}

pub fn flake_gate_row() -> Look {
    let lit = role(|palette| palette.overlays.flake_gate_row_hover);
    mutator()
        .hover(lit)
        .selected(lit)
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.overlays.flake_gate_row
        })))
}

pub fn flake_gate_sign_off() -> Look {
    mutator()
        .rest(role(|palette| palette.card.edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.overlays.flake_gate_sign_off
        })))
}

pub fn flake_sign_off_button() -> Look {
    mutator()
        .rest(role(|palette| palette.card.edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.overlays.flake_sign_off_button
        })))
}

fn chip_face(chosen: bool, hovered: bool) -> theme::Color {
    role(|palette| match (chosen, hovered) {
        (true, true) => palette.overlays.chat_settings_chip_chosen_hover,
        (true, false) => palette.overlays.chat_settings_chip_chosen,
        (false, true) => palette.overlays.chat_settings_chip_hover,
        (false, false) => palette.overlays.chat_settings_chip,
    })
}

fn pending_ring() -> theme::Color {
    role(|palette| palette.overlays.chat_settings_pending)
}

pub fn subagent_chip(chosen: bool, hovered: bool) -> Look {
    mutator()
        .rest(chip_face(chosen, hovered))
        .corners(corners(theme::with(|theme| theme.shape.mutator.menu.item)))
}

pub fn coordinator_model(allowed: bool, hovered: bool, awaiting: bool) -> Look {
    let toggle = subagent_chip(allowed, hovered);
    if awaiting {
        toggle.edge(2, pending_ring())
    } else {
        toggle
    }
}

pub fn coordinator_switch(on: bool, hovered: bool, pending: bool, radius: i32) -> Look {
    let track = if on {
        chip_face(true, hovered)
    } else {
        role(|palette| {
            if hovered {
                palette.overlays.coordinator_switch_off_hover
            } else {
                palette.overlays.coordinator_switch_off
            }
        })
    };
    let switch = mutator()
        .rest(track)
        .mark(role(|palette| palette.overlays.coordinator_switch_knob))
        .corners(corners(radius));
    if pending {
        switch.edge(2, pending_ring())
    } else {
        switch
    }
}

pub fn window_control_panel() -> Look {
    mutator()
        .rest(role(|palette| palette.overlays.window_control_panel))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.overlays.window_control_panel
        })))
}

/// One of that panel's buttons, quiet until the panel has been seen and its
/// buttons answer.
pub fn window_control_button() -> Look {
    mutator()
        .rest(role(|palette| palette.overlays.window_control_button))
        .disabled(role(|palette| palette.overlays.window_control_preparing))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.overlays.window_control_button
        })))
}

pub fn vm_screen_band() -> Look {
    mutator()
        .rest(role(|palette| palette.overlays.vm_screen_band))
        .edge(1, role(|palette| palette.overlays.vm_screen_band_edge))
}

pub fn vm_screen_notice(face: Color) -> Look {
    plate(
        face,
        theme::with(|theme| theme.shape.mutator.overlays.vm_screen_notice),
    )
}
