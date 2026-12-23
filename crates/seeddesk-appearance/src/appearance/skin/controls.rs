//! The skins of the controls a person works: buttons, fields, check boxes,
//! switches, sliders, tabs, scrollbars and progress tracks.
//!
//! Each kind's painter matches the variant its surface resolves ([`Kind::variant_for`]) against
//! every variant it carries ([`Kind::variants`]), standard last; a kind that carries standard
//! alone matches nothing else.
//!
//! A standard skin draws what its family always drew: where the shell and
//! the applications drew the same kind of control differently, it asks the
//! look's [`Family`] which.
#![allow(clippy::match_single_binding)]

use super::super::theme::Theme;
use super::bevelled;
use super::recipe::{content_offset, drawn, Subject};
use super::{
    mutator, Area, Corner, Corners, Family, Icon, Kind, Look, Painter, Part, Shaped, State,
    BEVELLED,
};

/// Whether a look belongs to the applications — their shared widgets, their
/// forms and Settings — whose standard controls were drawn by one canvas.
const fn applications(look: &Look) -> bool {
    matches!(
        look.family,
        Family::Widgets | Family::Forms | Family::Settings
    )
}

/// How far a checked check box's mark stands inside its outline, in logical
/// pixels: the shell's check box is a square filled this far inside its
/// edge, and the applications' tick is fitted this far inside theirs.
pub const CHECK_MARK_INSET: i32 = 4;

/// How far the applications' switch knob stands inside its track, in
/// logical pixels.
pub const SWITCH_KNOB_INSET: i32 = 3;

pub(super) fn face(painter: &mut dyn Painter, area: Area, look: &Look, state: State) {
    if let Some(shaped) = look.shaped(area, state) {
        painter.part(Part::Ground);
        painter.shaped(&shaped);
    }
    if let (true, Some(focus)) = (state.focused, look.focus) {
        painter.part(Part::Edge);
        painter.outline(area, focus.width as i32, focus.color);
    }
}

pub fn button(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::Button, area, look, state);
    let subject = Subject::new(Kind::Button, std::slice::from_ref(&area), look, state);
    let mut standard =
        |painter: &mut dyn Painter| button_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        button_variant(painter, theme, area, look, state);
    }
}

fn button_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    match Kind::Button.variant_for(theme, look) {
        BEVELLED => {
            let bevel = look.bevel_in(theme);
            bevelled::raised(painter, area, look.face(state), bevel, state.pressed);
        }
        _ => face(painter, area, look, state),
    }
}

/// The box a button drawn by [`button`] carries its label or mark in: its
/// own box, which a held bevelled button carries a step down and right with
/// its face, and a theme's recipe wherever it says.
#[must_use]
pub fn button_inside(theme: &Theme, area: Area, look: &Look, state: State) -> Area {
    match Kind::Button.variant_for(theme, look) {
        BEVELLED if state.pressed => Area {
            x: area.x + 1,
            y: area.y + 1,
            ..area
        },
        _ => {
            let (x, y) = content_offset(Kind::Button, theme, area, look, state);
            Area {
                x: area.x.saturating_add(x),
                y: area.y.saturating_add(y),
                ..area
            }
        }
    }
}

/// Draws field ground and outline only; caller places text, [`field::selection`], and
/// [`field::caret`]. Bevelled fields sink in and draw an inner `look.edge` line when focused or
/// hovered.
pub fn field(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::Field, area, look, state);
    let subject = Subject::new(Kind::Field, std::slice::from_ref(&area), look, state);
    let mut standard = |painter: &mut dyn Painter| field_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        field_variant(painter, theme, area, look, state);
    }
}

fn field_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    match Kind::Field.variant_for(theme, look) {
        BEVELLED => {
            bevelled::sunken(painter, area, look.face(state), look.bevel_in(theme));
            if let (true, Some(edge)) = (state.focused || state.hovered, look.edge) {
                bevelled::bands(painter, area, 1, edge.color, edge.color);
            }
        }
        _ => face(painter, area, look, state),
    }
}

pub mod field {
    use super::super::super::theme::Theme;
    use super::super::{Area, Kind, Look, Painter, Part};

    /// Draws selection in `look.selected` with a `look.edge` foot line when set, marking the
    /// selection without dimming text when the selection face barely contrasts with the field.
    pub fn selection(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
        let Some(color) = look.selected else {
            return;
        };
        match Kind::Field.variant_for(theme, look) {
            _ => {
                painter.part(Part::State);
                painter.fill(area, color);
                if let Some(edge) = look.edge {
                    let width = (edge.width.round() as i32).clamp(1, area.height.max(1));
                    painter.part(Part::Edge);
                    painter.fill(
                        Area::new(area.x, area.bottom() - width, area.width, width),
                        edge.color,
                    );
                }
            }
        }
    }

    pub fn caret(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
        match Kind::Field.variant_for(theme, look) {
            _ => {
                painter.part(Part::Mark);
                painter.fill(area, look.mark);
            }
        }
    }
}

/// Check box outline and `state.selected` mark: shell draws both in `disabled` face when disabled;
/// applications draw a rounded edged face with tick; Mutator ticks across the whole box.
pub fn check_box(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::CheckBox, area, look, state);
    let subject = Subject {
        icon: Some(Icon::Check),
        ..Subject::new(Kind::CheckBox, std::slice::from_ref(&area), look, state)
    };
    let mut standard =
        |painter: &mut dyn Painter| check_box_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        check_box_variant(painter, theme, area, look, state);
    }
}

fn check_box_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    match Kind::CheckBox.variant_for(theme, look) {
        _ if look.family == Family::Mutator => mutator::check_box(painter, area, look, state),
        _ if applications(look) => {
            face(painter, area, look, state);
            if state.selected {
                painter.part(Part::Mark);
                painter.icon(area.inset(CHECK_MARK_INSET), Icon::Check, look.mark);
            }
        }
        _ => {
            let dim = look.disabled.filter(|_| state.disabled);
            if let Some(edge) = look.edge {
                painter.part(Part::Edge);
                painter.outline(area, edge.width as i32, dim.unwrap_or(edge.color));
            }
            if state.selected {
                painter.part(Part::Mark);
                painter.fill(area.inset(CHECK_MARK_INSET), dim.unwrap_or(look.mark));
            }
        }
    }
}

/// Switch track and `look.mark` knob (unused by shell). Applications draw a pill track and disc
/// knob (`SWITCH_KNOB_INSET`); Mutator centers its round knob when `state.mixed`.
pub fn switch(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::Switch, area, look, state);
    let knob = switch_knob(area, look, state);
    let subject = Subject {
        thumb: Some(knob),
        filled: state.selected.then(|| {
            let inset = area.right().saturating_sub(knob.right());
            let x = area.x.saturating_add(inset);
            Area {
                x,
                width: knob.x.saturating_sub(x),
                ..knob
            }
        }),
        ..Subject::new(Kind::Switch, std::slice::from_ref(&area), look, state)
    };
    let mut standard = |painter: &mut dyn Painter| {
        switch_variant(painter, theme, area, look, state);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        switch_variant(painter, theme, area, look, state);
    }
}

/// Where a switch's knob stands in each family's track, held between the two ends while mixed.
pub(super) fn switch_knob(area: Area, look: &Look, state: State) -> Area {
    let inset = match look.family {
        Family::Mutator => mutator::SWITCH_KNOB_INSET,
        Family::Widgets | Family::Forms | Family::Settings => SWITCH_KNOB_INSET,
        Family::Shell => 2,
    };
    let side = area.height.saturating_sub(inset * 2).max(1);
    let x = if state.selected {
        area.right().saturating_sub(inset).saturating_sub(side)
    } else if state.mixed {
        area.x.saturating_add(area.width.saturating_sub(side) / 2)
    } else {
        area.x.saturating_add(inset)
    };
    Area::new(x, area.y.saturating_add(inset), side, side)
}

/// The corners a control's own outline runs round, which the applications give a switch whatever
/// its look's corners.
pub(super) fn outline_corners(kind: Kind, area: Area, look: &Look) -> Corners {
    if matches!(kind, Kind::Switch) && applications(look) {
        pill(area)
    } else {
        look.corners
    }
}

fn switch_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    match Kind::Switch.variant_for(theme, look) {
        _ if look.family == Family::Mutator => mutator::switch(painter, theme, area, look, state),
        _ if applications(look) => {
            face(
                painter,
                area,
                &Look {
                    corners: pill(area),
                    ..*look
                },
                state,
            );
            let side = (area.height - SWITCH_KNOB_INSET * 2).max(1);
            let knob = Area::new(
                if state.selected {
                    area.right() - SWITCH_KNOB_INSET - side
                } else {
                    area.x + SWITCH_KNOB_INSET
                },
                area.y + SWITCH_KNOB_INSET,
                side,
                side,
            );
            // The applications have always laid the knob down as an area.
            painter.part(Part::Ground);
            painter.shaped(&Shaped {
                corners: pill(knob),
                ..Shaped::plain(knob, look.mark)
            });
        }
        _ => {
            face(painter, area, look, state);
            let side = area.height.min(area.width);
            let knob = Area {
                x: if state.selected {
                    area.right() - side
                } else {
                    area.x
                },
                width: side,
                height: side,
                ..area
            }
            .inset(2);
            painter.part(Part::Mark);
            painter.shaped(&Shaped {
                corners: look.corners,
                ..Shaped::plain(knob, look.mark)
            });
        }
    }
}

/// Slider with `filled` in logical pixels from track start, `rest` track, `selected` fill, and
/// `mark` (or `pressed`) handle; unused by shell.
pub fn slider(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    filled: i32,
    handle: Area,
    look: &Look,
    state: State,
) {
    let subject = Subject {
        filled: (filled > 0).then(|| Area {
            width: filled.min(track.width),
            ..track
        }),
        thumb: Some(handle),
        ..Subject::new(Kind::Slider, std::slice::from_ref(&track), look, state)
    };
    let mut standard = |painter: &mut dyn Painter| {
        slider_variant(painter, theme, track, filled, handle, look, state);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        slider_variant(painter, theme, track, filled, handle, look, state);
    }
}

fn slider_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    filled: i32,
    handle: Area,
    look: &Look,
    state: State,
) {
    match Kind::Slider.variant_for(theme, look) {
        _ => {
            face(painter, track, look, State::REST);
            if let (Some(color), true) = (look.selected, filled > 0) {
                painter.part(Part::State);
                painter.fill(
                    Area {
                        width: filled.min(track.width),
                        ..track
                    },
                    color,
                );
            }
            painter.part(Part::Mark);
            painter.shaped(&Shaped {
                corners: look.corners,
                ..Shaped::plain(
                    handle,
                    look.pressed.filter(|_| state.pressed).unwrap_or(look.mark),
                )
            });
        }
    }
}

/// Slider track alone for callers placing parts themselves, allowing `filled` anywhere along the
/// track; applications draw pill track and pill fill.
pub fn slider_track(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    filled: Area,
    look: &Look,
) {
    let subject = Subject {
        filled: Some(filled).filter(|filled| !filled.is_empty()),
        ..Subject::new(
            Kind::Slider,
            std::slice::from_ref(&track),
            look,
            State::REST,
        )
    };
    let mut standard = |painter: &mut dyn Painter| {
        slider_track_variant(painter, theme, track, filled, look);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        slider_track_variant(painter, theme, track, filled, look);
    }
}

fn slider_track_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    filled: Area,
    look: &Look,
) {
    match Kind::Slider.variant_for(theme, look) {
        _ => {
            let corners = if applications(look) {
                pill(track)
            } else {
                look.corners
            };
            face(painter, track, &Look { corners, ..*look }, State::REST);
            if let (Some(color), false) = (look.selected, filled.is_empty()) {
                painter.part(Part::State);
                painter.shaped(&Shaped {
                    corners,
                    ..Shaped::plain(filled, color)
                });
            }
        }
    }
}

/// A slider's handle alone, where its surface placed it: in `look`'s mark
/// colour, or its pressed face while it is held (`state.pressed`), in its
/// corners. The applications have always laid their handle down as an area.
pub fn slider_handle(
    painter: &mut dyn Painter,
    theme: &Theme,
    handle: Area,
    look: &Look,
    state: State,
) {
    let subject = Subject {
        thumb: Some(handle),
        ..Subject::new(Kind::Slider, &[], look, state)
    };
    let mut standard = |painter: &mut dyn Painter| {
        slider_handle_variant(painter, theme, handle, look, state);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        slider_handle_variant(painter, theme, handle, look, state);
    }
}

fn slider_handle_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    handle: Area,
    look: &Look,
    state: State,
) {
    match Kind::Slider.variant_for(theme, look) {
        _ => {
            painter.part(if applications(look) {
                Part::Ground
            } else {
                Part::Mark
            });
            painter.shaped(&Shaped {
                corners: look.corners,
                ..Shaped::plain(
                    handle,
                    look.pressed.filter(|_| state.pressed).unwrap_or(look.mark),
                )
            });
        }
    }
}

fn pill(area: Area) -> Corners {
    Corners::all(Corner::Round((area.height / 2) as f32))
}

/// Tab lit in `selected` or `hovered` face; bevelled tabs stand out on a bevel, with the selected
/// tab open along its foot into the page below.
pub fn tab(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::Tab, area, look, state);
    let subject = Subject::new(Kind::Tab, std::slice::from_ref(&area), look, state);
    let mut standard = |painter: &mut dyn Painter| tab_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        tab_variant(painter, theme, area, look, state);
    }
}

fn tab_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    match Kind::Tab.variant_for(theme, look) {
        BEVELLED => {
            let bevel = look.bevel_in(theme);
            let face = look.face(state);
            bevelled::raised(painter, area, face, bevel, false);
            if let (true, Some(face)) = (state.selected, face) {
                let depth = bevel.width as i32;
                painter.part(Part::Ground);
                painter.fill(
                    Area::new(
                        area.x + depth,
                        area.bottom() - depth,
                        (area.width - 2 * depth).max(0),
                        depth,
                    ),
                    face,
                );
            }
        }
        _ => face(painter, area, look, state),
    }
}

/// The corner radius of the applications' scrollbar track, which
/// [`scrollbar`] fills square whatever the look's corners.
pub const APPLICATIONS_SCROLL_TRACK_RADIUS: i32 = 0;

/// Scrollbar with `rest` track and `mark` (or `pressed` when held or reached for) thumb;
/// applications keep track square regardless of `look.corners` while rounding the thumb, and
/// bevelled thumbs stand raised.
pub fn scrollbar(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    thumb: Area,
    look: &Look,
    state: State,
) {
    let subject = Subject {
        thumb: Some(thumb),
        ..Subject::new(Kind::Scrollbar, std::slice::from_ref(&track), look, state)
    };
    let mut standard = |painter: &mut dyn Painter| {
        scrollbar_variant(painter, theme, track, thumb, look, state);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        scrollbar_variant(painter, theme, track, thumb, look, state);
    }
}

fn scrollbar_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    thumb: Area,
    look: &Look,
    state: State,
) {
    let thumb_face = look.pressed.filter(|_| state.pressed).unwrap_or(look.mark);
    match Kind::Scrollbar.variant_for(theme, look) {
        BEVELLED => {
            if let Some(color) = look.rest {
                painter.part(Part::Ground);
                painter.fill(track, color);
            }
            bevelled::raised(
                painter,
                thumb,
                Some(thumb_face),
                look.bevel_in(theme),
                false,
            );
        }
        _ if applications(look) => {
            if let Some(color) = look.rest {
                painter.part(Part::Ground);
                painter.fill(track, color);
            }
            painter.part(Part::Mark);
            painter.shaped(&Shaped {
                corners: look.corners,
                ..Shaped::plain(thumb, thumb_face)
            });
        }
        _ => {
            if let Some(color) = look.rest {
                painter.part(Part::Ground);
                painter.shaped(&Shaped {
                    corners: look.corners,
                    ..Shaped::plain(track, color)
                });
            }
            painter.part(Part::Mark);
            painter.shaped(&Shaped {
                corners: look.corners,
                ..Shaped::plain(
                    thumb,
                    look.pressed.filter(|_| state.pressed).unwrap_or(look.mark),
                )
            });
        }
    }
}

/// A progress track, or a reading of how far something stands: its track in
/// `look`'s resting face and the length done (`filled`, in the painter's
/// units from its start) in its mark colour.
pub fn progress(painter: &mut dyn Painter, theme: &Theme, track: Area, filled: i32, look: &Look) {
    let subject = Subject {
        filled: (filled > 0).then(|| Area {
            width: filled.min(track.width),
            ..track
        }),
        ..Subject::new(
            Kind::Progress,
            std::slice::from_ref(&track),
            look,
            State::REST,
        )
    };
    let mut standard = |painter: &mut dyn Painter| {
        progress_variant(painter, theme, track, filled, look);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        progress_variant(painter, theme, track, filled, look);
    }
}

fn progress_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    filled: i32,
    look: &Look,
) {
    match Kind::Progress.variant_for(theme, look) {
        _ => {
            if let Some(color) = look.rest {
                painter.part(Part::Ground);
                painter.shaped(&Shaped {
                    corners: look.corners,
                    ..Shaped::plain(track, color)
                });
            }
            if filled > 0 {
                painter.part(Part::State);
                painter.shaped(&Shaped {
                    corners: look.corners,
                    ..Shaped::plain(
                        Area {
                            width: filled.min(track.width),
                            ..track
                        },
                        look.mark,
                    )
                });
            }
        }
    }
}

/// Progress track (`rest`, `look.corners`) with caller-placed `done` (`mark`, `done_corners`),
/// supporting inset fills or indeterminate travelling marks.
pub fn progress_parts(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    done: Area,
    done_corners: Corners,
    look: &Look,
) {
    let subject = Subject {
        filled: Some(done).filter(|done| !done.is_empty()),
        ..Subject::new(
            Kind::Progress,
            std::slice::from_ref(&track),
            look,
            State::REST,
        )
    };
    let mut standard = |painter: &mut dyn Painter| {
        progress_parts_variant(painter, theme, track, done, done_corners, look);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        progress_parts_variant(painter, theme, track, done, done_corners, look);
    }
}

fn progress_parts_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    track: Area,
    done: Area,
    done_corners: Corners,
    look: &Look,
) {
    match Kind::Progress.variant_for(theme, look) {
        _ => {
            if let (Some(color), false) = (look.rest, track.is_empty()) {
                painter.part(Part::Ground);
                painter.shaped(&Shaped {
                    corners: look.corners,
                    ..Shaped::plain(track, color)
                });
            }
            if !done.is_empty() {
                painter.part(Part::State);
                painter.shaped(&Shaped {
                    corners: done_corners,
                    ..Shaped::plain(done, look.mark)
                });
            }
        }
    }
}
