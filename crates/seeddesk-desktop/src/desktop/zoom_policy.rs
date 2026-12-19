//! Screen magnification policy (GNOME Super+Alt+8/=/- and Settings, persisted across sessions):
//! declares `DesktopAppearance::zoom_percent` and a source anchor while input stays at unmagnified
//! desktop coordinates.
//! Pointer mode keeps the pointer's screen place; focus/caret center reported geometry; the lock
//! screen stays magnified so zoom users can unlock.

use super::*;

/// The 8, = and - of Super+Alt+8, Super+Alt+= and Super+Alt+-.
pub(super) const ZOOM_TOGGLE_EVDEV_CODE: u32 = 9;
pub(super) const ZOOM_IN_EVDEV_CODE: u32 = 13;
pub(super) const ZOOM_OUT_EVDEV_CODE: u32 = 12;
use seeddesk_ui::accessibility::service::{ZoomFollow, ZoomTracking, ZOOM_STEPS};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ZoomChoice {
    pub(super) on: bool,
    /// How much, kept while magnification is off so turning it on again
    /// brings back what the person had.
    pub(super) percent: u32,
    #[serde(default)]
    pub(super) follow: ZoomFollow,
}

impl Default for ZoomChoice {
    fn default() -> Self {
        Self {
            on: false,
            percent: 200,
            follow: ZoomFollow::Pointer,
        }
    }
}

pub(super) fn zoom_percent(state: &DesktopState) -> Option<u32> {
    let choice = persistent_state(state).zoom;
    choice.on.then_some(nearest_zoom_step(choice.percent))
}

/// The chosen follow result. None deliberately retains pointer magnification;
/// the status lets Settings explain why a requested target cannot be followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ZoomTarget {
    pub(super) anchor: Option<Rect>,
    pub(super) tracking: ZoomTracking,
}

/// Call after settle_shell_text_input on each answered event because shell text context settles
/// after painting.
pub(super) fn zoom_target(state: &DesktopState) -> ZoomTarget {
    let choice = persistent_state(state).zoom;
    let result = |tracking| ZoomTarget {
        anchor: None,
        tracking,
    };
    if !choice.on {
        return result(ZoomTracking::Disabled);
    }
    if choice.follow == ZoomFollow::Pointer {
        return result(ZoomTracking::Pointer);
    }
    let shell = generation_state(state);
    let area = match choice.follow {
        ZoomFollow::KeyboardFocus => shell
            .shell_focus
            .as_ref()
            .and_then(|focus| focus.outline.and_then(logical_zoom_outline)),
        // An active shell field owns its caret even while the selected native
        // window remains recorded. The text context already validates the
        // current shell owner and field lifetime.
        ZoomFollow::TextCaret => (InteractionRoute::of(state).keyboard()
            == InteractionOwner::Shell)
            .then(shell_text_input_context)
            .flatten()
            .and_then(|input| {
                let output = state.outputs.get(input.output)?;
                let cursor = input.context.cursor_rectangle;
                Some(Rect {
                    x: output.x.checked_add(cursor.x)?,
                    y: output.y.checked_add(cursor.y)?,
                    width: cursor.width,
                    height: cursor.height,
                })
            }),
        ZoomFollow::Pointer => unreachable!("pointer resolved above"),
    };
    let area = if let Some(area) = area {
        area
    } else {
        let native = &state.target_geometry;
        if InteractionRoute::of(state).keyboard() != InteractionOwner::Shell
            || native.window.is_none()
            || native.window != state.focused_window
        {
            return result(ZoomTracking::Unavailable);
        }
        match match choice.follow {
            ZoomFollow::KeyboardFocus => native.focus,
            ZoomFollow::TextCaret => native.caret,
            ZoomFollow::Pointer => unreachable!("pointer resolved above"),
        } {
            seeddesk_core::desktop_protocol::TargetGeometry::Rectangle { rectangle } => rectangle,
            seeddesk_core::desktop_protocol::TargetGeometry::Offscreen => {
                return result(ZoomTracking::Offscreen)
            }
            seeddesk_core::desktop_protocol::TargetGeometry::Unavailable => {
                return result(ZoomTracking::Unavailable)
            }
        }
    };
    match visible_zoom_anchor(area, &state.outputs) {
        Some(anchor) => ZoomTarget {
            anchor: Some(leading_zoom_anchor(
                anchor,
                &state.outputs,
                nearest_zoom_step(choice.percent),
            )),
            tracking: ZoomTracking::Following,
        },
        None => result(ZoomTracking::Offscreen),
    }
}

/// Finalize after the current shell text context is settled. Observation is
/// transient generation policy, never a durable preference write on motion.
pub(super) fn settle_zoom_target(state: &mut DesktopState) {
    let choice = persistent_state(state).zoom;
    let anchor = zoom_target(state).anchor;
    let observe = (choice.on
        && choice.follow != ZoomFollow::Pointer
        && state.focused_window.is_some()
        && generation_state(state).shell_focus.is_none()
        && InteractionRoute::of(state).keyboard() == InteractionOwner::Shell)
        // Typing sparks fly from the same caret.
        || typing_sparks_observe_caret(state);
    if state.appearance.zoom_anchor != anchor || state.appearance.observe_target_geometry != observe
    {
        state.appearance.zoom_anchor = anchor;
        state.appearance.observe_target_geometry = observe;
    }
}

const MAGNIFIED_SIGN_INSET: i32 = 4;
const MAGNIFIED_SHARE_DOT_LIMIT: usize = 3;

fn is_mirror_output(state: &DesktopState, index: usize) -> bool {
    state
        .displays
        .get(index)
        .is_some_and(|display| display.mirror_of.is_some())
}

fn magnified_sign_side(output: Rect, percent: u32) -> i32 {
    let scaled = i32::try_from(i64::from(PORTAL_INDICATOR_HEIGHT) * i64::from(percent) / 100)
        .unwrap_or(PORTAL_INDICATOR_HEIGHT);
    let cap = output.width.min(output.height) / 10;
    scaled.min(cap).max(PORTAL_INDICATOR_HEIGHT)
}

/// Viewport mapping must match Magnifier::viewport in src/compositor/rendering.rs.
fn signs_stand_left(state: &DesktopState, percent: u32, signs: usize) -> bool {
    let (followed_x, followed_y) =
        state
            .appearance
            .zoom_anchor
            .map_or((state.pointer.x, state.pointer.y), |area| {
                (
                    f64::from(area.x) + f64::from(area.width) / 2.0,
                    f64::from(area.y) + f64::from(area.height) / 2.0,
                )
            });
    let Some(output) = state
        .outputs
        .iter()
        .enumerate()
        .filter(|(index, _)| !is_mirror_output(state, *index))
        .map(|(_, output)| *output)
        .find(|output| {
            followed_x >= f64::from(output.x)
                && followed_y >= f64::from(output.y)
                && followed_x < f64::from(output.right())
                && followed_y < f64::from(output.bottom())
        })
    else {
        return false;
    };
    let screen_pos = |px: f64, py: f64| -> Option<(f64, f64)> {
        let local_x = px - f64::from(output.x);
        let local_y = py - f64::from(output.y);
        if local_x < 0.0
            || local_y < 0.0
            || local_x >= f64::from(output.width)
            || local_y >= f64::from(output.height)
        {
            return None;
        }
        let Some(anchor) = state.appearance.zoom_anchor else {
            return Some((local_x, local_y));
        };
        let axis =
            |extent: i32, anchor_start: i32, anchor_extent: i32, local: f64| -> Option<f64> {
                let extent_f = f64::from(extent);
                let shown = 100.0 / f64::from(percent);
                let view = (extent_f * shown).round().clamp(1.0, extent_f);
                let anchor_mid = f64::from(anchor_start) + f64::from(anchor_extent) / 2.0;
                let begin = (anchor_mid - view / 2.0)
                    .round()
                    .clamp(0.0, extent_f - view);
                let screen = (local - begin) * f64::from(percent) / 100.0;
                (0.0 <= screen && screen < extent_f).then_some(screen)
            };
        let sx = axis(output.width, anchor.x - output.x, anchor.width, local_x)?;
        let sy = axis(output.height, anchor.y - output.y, anchor.height, local_y)?;
        Some((sx, sy))
    };
    let side = magnified_sign_side(output, percent);
    let box_width = i32::try_from(signs).unwrap_or(0) * side;
    let left_limit = f64::from(MAGNIFIED_SIGN_INSET + box_width + side);
    let right_start = f64::from(output.width - MAGNIFIED_SIGN_INSET - box_width - side);
    let bottom_start = f64::from(output.height - MAGNIFIED_SIGN_INSET - side * 2);
    let away_from = |(sx, sy): (f64, f64)| -> Option<bool> {
        if sy < bottom_start {
            return None;
        }
        if sx < left_limit {
            Some(false)
        } else if sx >= right_start {
            Some(true)
        } else {
            None
        }
    };
    if let Some(stand_left) = screen_pos(followed_x, followed_y).and_then(away_from) {
        return stand_left;
    }
    if let Some(stand_left) = screen_pos(state.pointer.x, state.pointer.y).and_then(away_from) {
        return stand_left;
    }
    let output_mid =
        (i64::from(output.x) + i64::from(output.width) / 2) * i64::from(SCENE_UNITS_PER_PIXEL);
    state.appearance.unmagnified.elements.iter().any(|element| {
        element.rectangle.fits(output) && i64::from(element.rectangle.x) < output_mid
    })
}

/// Builds the unmagnified corner privacy-signs box when zoomed, including on the lock screen.
/// Any new desktop privacy indicator must also be added here so it stays visible when zoomed away
/// from the bar and plates.
fn magnified_signs(state: &DesktopState) -> seeddesk_core::desktop_protocol::UnmagnifiedArt {
    let Some(percent) = zoom_percent(state) else {
        return seeddesk_core::desktop_protocol::UnmagnifiedArt::default();
    };
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let recording = recording_rgba();
    let warning = shell_rgba(|palette| palette.status.warning);
    let mut signs: Vec<(StatusMark, usize, [u8; 4])> = Vec::with_capacity(3);
    if let Some(dot) = status_microphone_dot() {
        let color = match dot {
            MicrophoneDot::Recording => recording,
            MicrophoneDot::Unsure => warning,
        };
        signs.push((StatusMark::Microphone, 1, color));
    }
    if let Some(live) = camera_sign(state) {
        signs.push((
            StatusMark::Camera,
            1,
            if live { recording } else { warning },
        ));
    }
    if !generation_state(state).locked() {
        let shares = portal_live_shares(state)
            .len()
            .min(MAGNIFIED_SHARE_DOT_LIMIT);
        if shares > 0 {
            signs.push((StatusMark::Display, shares, recording));
        }
    }
    if signs.is_empty() {
        return seeddesk_core::desktop_protocol::UnmagnifiedArt::default();
    }
    let stand_left = signs_stand_left(state, percent, signs.len());
    let ground = portal_indicator_rgba();
    let mark_color = text_rgba();
    let mut solids = Vec::with_capacity(state.outputs.len() * 5);
    let mut rasters = Vec::with_capacity(state.outputs.len() * 8);
    for (index, &output) in state.outputs.iter().enumerate() {
        if is_mirror_output(state, index) {
            continue;
        }
        let side = magnified_sign_side(output, percent);
        let width = i32::try_from(signs.len()).unwrap_or(0) * side;
        let x = if stand_left {
            output.x + MAGNIFIED_SIGN_INSET
        } else {
            output.right() - MAGNIFIED_SIGN_INSET - width
        };
        let y = output.bottom() - MAGNIFIED_SIGN_INSET - side;
        let box_rect = Rect {
            x,
            y,
            width,
            height: side,
        };
        if box_rect.x < output.x
            || box_rect.y < output.y
            || box_rect.right() > output.right()
            || box_rect.bottom() > output.bottom()
        {
            continue;
        }
        let grid = OutputGrid::of(state, index);
        push_solid(&mut solids, box_rect, ground, false);
        push_border(&mut solids, box_rect, recording);
        let mut layers = SceneLayers::new(&mut solids, &mut rasters, true);
        let mark_half = side * 3 / 8;
        let dot_half = (side / 8).max(1);
        let dot_dy = side * 5 / 16;
        for (cell, &(mark, dots, dot_rgba)) in signs.iter().enumerate() {
            let cx = box_rect.x + i32::try_from(cell).unwrap_or(0) * side + side / 2;
            let cy = box_rect.y + side / 2;
            push_status_mark(&mut layers, grid, mark, (cx, cy), mark_half, mark_color);
            let dot_x = cx + side / 4;
            for dot_index in 0..dots {
                let dot_y = match dot_index {
                    0 => cy - dot_dy,
                    1 => cy,
                    _ => cy + dot_dy,
                };
                push_status_mark(
                    &mut layers,
                    grid,
                    StatusMark::Dot,
                    (dot_x, dot_y),
                    dot_half,
                    dot_rgba,
                );
            }
        }
    }
    if seeddesk_ui::appearance::high_contrast() {
        apply_solid_contrast(&mut solids);
    }
    let (elements, rasters) = finalize_scene_layers(solids, &rasters);
    seeddesk_core::desktop_protocol::UnmagnifiedArt { elements, rasters }
}

/// Settles the magnification target and the unmagnified privacy-signs box for
/// every desktop response, including responses that reuse a retained scene.
pub(super) fn settle_magnification(state: &mut DesktopState) {
    settle_zoom_target(state);
    let unmagnified = magnified_signs(state);
    if state.appearance.unmagnified != unmagnified {
        state.mutate_composition_outputs(|protocol| {
            protocol.appearance.unmagnified = unmagnified;
        });
    }
}

/// Clamps the anchor to the single output containing most of it (ties preserve output order).
/// Never snaps a wholly offscreen target onto a visible display.
fn visible_zoom_anchor(area: Rect, outputs: &[Rect]) -> Option<Rect> {
    if area.width < 0 || area.height <= 0 {
        return None;
    }
    // A zero-width insertion cursor is a real line; one source pixel makes
    // it addressable by the viewport without guessing its position.
    let area = Rect {
        width: area.width.max(1),
        ..area
    };
    let mut best: Option<(i64, Rect)> = None;
    for output in outputs {
        let x = area.x.max(output.x);
        let y = area.y.max(output.y);
        let right = (i64::from(area.x) + i64::from(area.width))
            .min(i64::from(output.x) + i64::from(output.width));
        let bottom = (i64::from(area.y) + i64::from(area.height))
            .min(i64::from(output.y) + i64::from(output.height));
        let width = right - i64::from(x);
        let height = bottom - i64::from(y);
        if width <= 0 || height <= 0 {
            continue;
        }
        let coverage = width * height;
        if best.is_none_or(|(previous, _)| coverage > previous) {
            best = Some((
                coverage,
                Rect {
                    x,
                    y,
                    width: width as i32,
                    height: height as i32,
                },
            ));
        }
    }
    best.map(|(_, anchor)| anchor)
}

/// Broker centers on the anchor, so clamp oversized anchors from top-left to keep control labels in
/// view.
fn leading_zoom_anchor(anchor: Rect, outputs: &[Rect], percent: u32) -> Rect {
    let Some(output) = outputs.iter().find(|output| {
        anchor.x >= output.x
            && anchor.y >= output.y
            && i64::from(anchor.x) + i64::from(anchor.width)
                <= i64::from(output.x) + i64::from(output.width)
            && i64::from(anchor.y) + i64::from(anchor.height)
                <= i64::from(output.y) + i64::from(output.height)
    }) else {
        return anchor;
    };
    let shown = |extent: i32| {
        let part = i64::from(extent) * 100 / i64::from(percent.max(100));
        i32::try_from(part).unwrap_or(extent).max(1)
    };
    Rect {
        width: anchor.width.min(shown(output.width)),
        height: anchor.height.min(shown(output.height)),
        ..anchor
    }
}

fn logical_zoom_outline(area: SceneRect) -> Option<Rect> {
    if area.width <= 0 || area.height <= 0 {
        return None;
    }
    let unit = i64::from(SCENE_UNITS_PER_PIXEL);
    let x = i64::from(area.x).div_euclid(unit);
    let y = i64::from(area.y).div_euclid(unit);
    let right = (area.right() + unit - 1).div_euclid(unit);
    let bottom = (area.bottom() + unit - 1).div_euclid(unit);
    Some(Rect {
        x: x.try_into().ok()?,
        y: y.try_into().ok()?,
        width: (right - x).try_into().ok()?,
        height: (bottom - y).try_into().ok()?,
    })
}

fn nearest_zoom_step(percent: u32) -> u32 {
    ZOOM_STEPS
        .into_iter()
        .min_by_key(|step| step.abs_diff(percent))
        .expect("there are steps")
}

pub(super) fn choose_zoom(state: &mut DesktopState, on: bool, percent: u32) {
    let percent = nearest_zoom_step(percent);
    update_persistent_state(state, |persistent| {
        persistent.zoom.on = on;
        persistent.zoom.percent = percent;
    });
}

pub(super) fn choose_zoom_follow(state: &mut DesktopState, follow: ZoomFollow) {
    if persistent_state(state).zoom.follow != follow {
        update_persistent_state(state, |persistent| persistent.zoom.follow = follow);
    }
}

pub(super) fn apply_zoom_shortcut(state: &mut DesktopState, shortcut: FixedShortcut) {
    let choice = persistent_state(state).zoom;
    let current = nearest_zoom_step(choice.percent);
    let index = ZOOM_STEPS
        .iter()
        .position(|step| *step == current)
        .expect("a nearest step is a step");
    match shortcut {
        FixedShortcut::ZoomToggle => choose_zoom(state, !choice.on, current),
        FixedShortcut::ZoomIn if !choice.on => choose_zoom(state, true, current),
        FixedShortcut::ZoomIn => {
            choose_zoom(
                state,
                true,
                ZOOM_STEPS[(index + 1).min(ZOOM_STEPS.len() - 1)],
            );
        }
        FixedShortcut::ZoomOut if choice.on && index == 0 => choose_zoom(state, false, current),
        FixedShortcut::ZoomOut if choice.on => choose_zoom(state, true, ZOOM_STEPS[index - 1]),
        _ => {}
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::*;

    #[test]
    fn a_target_wider_than_the_magnified_view_shows_its_start() {
        let outputs = [
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            Rect {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ];
        // A form row across a maximized window at 200 %: the view is 960
        // wide, so the anchor keeps the row's first 960 pixels, its radio
        // and words, and the view centred on it starts at the row's start.
        let row = Rect {
            x: 2200,
            y: 700,
            width: 1600,
            height: 42,
        };
        assert_eq!(
            leading_zoom_anchor(row, &outputs, 200),
            Rect {
                x: 2200,
                y: 700,
                width: 960,
                height: 42
            }
        );
        // A tall target keeps its top; at 400 % the view is 480 by 270.
        let panel = Rect {
            x: 100,
            y: 100,
            width: 300,
            height: 900,
        };
        assert_eq!(
            leading_zoom_anchor(panel, &outputs, 400),
            Rect {
                x: 100,
                y: 100,
                width: 300,
                height: 270
            }
        );
        let button = Rect {
            x: 100,
            y: 100,
            width: 120,
            height: 40,
        };
        assert_eq!(leading_zoom_anchor(button, &outputs, 800), button);
    }

    #[test]
    fn a_crossing_target_chooses_one_visible_output_without_snapping_an_offscreen_target() {
        let outputs = [
            Rect {
                x: -800,
                y: 0,
                width: 800,
                height: 600,
            },
            Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
        ];
        assert_eq!(
            visible_zoom_anchor(
                Rect {
                    x: -10,
                    y: 20,
                    width: 30,
                    height: 20
                },
                &outputs
            ),
            Some(Rect {
                x: 0,
                y: 20,
                width: 20,
                height: 20
            })
        );
        assert_eq!(
            visible_zoom_anchor(
                Rect {
                    x: -10,
                    y: 20,
                    width: 20,
                    height: 20
                },
                &outputs
            ),
            Some(Rect {
                x: -10,
                y: 20,
                width: 10,
                height: 20
            }),
            "ties retain output order"
        );
        assert_eq!(
            visible_zoom_anchor(
                Rect {
                    x: 900,
                    y: 20,
                    width: 2,
                    height: 20
                },
                &outputs
            ),
            None
        );
        assert_eq!(
            visible_zoom_anchor(
                Rect {
                    x: 25,
                    y: 20,
                    width: 0,
                    height: 20
                },
                &outputs
            ),
            Some(Rect {
                x: 25,
                y: 20,
                width: 1,
                height: 20
            }),
            "an actual insertion line retains its position"
        );
    }
}
