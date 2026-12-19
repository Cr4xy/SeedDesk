//! Draws the Resume/Cancel dwell-unpause overlay fixed at the primary display's middle-right edge
//! (clear of bars/power notice, above all panels/menus) so a stationary target remains reachable
//! while ordinary targets are inert.
//! Painting only: visibility is in dwell_controller_surface, and the dwell runtime consumes the
//! returned rectangles only once this composition is active.

use super::*;
use seeddesk_ui::appearance::skin;

pub(super) const DWELL_CONTROLLER_DRAW: WidgetSite = widget_site!(Draw);

/// Every box of the existing controller, in desktop logical pixels. Compact
/// layouts keep the same two labeled controls and omit explanatory text.
struct ControllerLayout {
    output: usize,
    panel: Rect,
    heading: Option<Rect>,
    hint: Option<Rect>,
    resume: Rect,
    cancel: Rect,
}

fn controller_on_output(state: &DesktopState, index: usize) -> Option<ControllerLayout> {
    let output = *state.outputs.get(index)?;
    if output.width <= 0 || output.height <= 0 {
        return None;
    }
    let line = body_font().line_height.max(1);
    let label = text_width(body_font(), &ui_text("Resume"))
        .max(text_width(body_font(), &ui_text("Cancel")));
    let heading_words = ui_text("Dwell clicking is paused");
    // Tries full layout, then compact side-by-side, then compact stacked using actual translated
    // text/line heights, refusing to squeeze labels into unreadable targets.
    for (padding, compact, stacked) in [
        ((line / 2).max(2), false, false),
        ((line / 5).max(2), true, false),
        ((line / 5).max(2), true, true),
        (2, true, false),
        (2, true, true),
    ] {
        let gap = if compact {
            padding
        } else {
            (line * 2 / 5).max(1)
        };
        let button_height = line + 2 * padding;
        let button_width = label + 2 * padding;
        let minimum_width = if stacked {
            button_width
        } else {
            button_width * 2 + gap
        } + 2 * padding;
        let desired_width = if compact {
            minimum_width
        } else {
            minimum_width.max(text_width(body_font(), &heading_words) + 2 * padding)
        };
        let width = desired_width.min(output.width);
        if width < minimum_width {
            continue;
        }
        let inner = width - 2 * padding;
        let heading_height = if compact { 0 } else { line };
        let hint_height = if compact {
            0
        } else {
            let hint = ui_text("Rest the pointer on Resume to click by resting again.");
            detail_font().line_height * wrapped_words(detail_font(), &hint, inner, 2).len() as i32
        };
        let introduction = if compact {
            0
        } else {
            heading_height + gap / 2 + hint_height + gap
        };
        let controls_height = if stacked {
            button_height * 2 + gap
        } else {
            button_height
        };
        let height = 2 * padding + introduction + controls_height;
        if height > output.height {
            continue;
        }
        let margin = (line * 3 / 5).min((output.width - width) / 2).max(0);
        let panel = Rect {
            x: output.x + output.width - width - margin,
            y: output.y + (output.height - height) / 2,
            width,
            height,
        };
        let left = panel.x + padding;
        let top = panel.y + padding + introduction;
        let button = if stacked { inner } else { (inner - gap) / 2 };
        return Some(ControllerLayout {
            output: index,
            panel,
            heading: (!compact).then_some(Rect {
                x: left,
                y: panel.y + padding,
                width: inner,
                height: line,
            }),
            hint: (!compact).then_some(Rect {
                x: left,
                y: panel.y + padding + heading_height + gap / 2,
                width: inner,
                height: hint_height,
            }),
            resume: Rect {
                x: left,
                y: top,
                width: button,
                height: button_height,
            },
            cancel: Rect {
                x: if stacked { left } else { left + button + gap },
                y: if stacked {
                    top + button_height + gap
                } else {
                    top
                },
                width: button,
                height: button_height,
            },
        });
    }
    None
}

/// Prefer the primary display, then a display that can actually hold the two
/// readable controls. No guessed rectangle is returned for an undrawable one.
fn controller_layout(state: &DesktopState) -> Option<ControllerLayout> {
    let primary = state.displays.iter().position(|display| display.primary);
    primary
        .and_then(|index| controller_on_output(state, index))
        .or_else(|| {
            (0..state.outputs.len())
                .filter(|index| Some(*index) != primary)
                .find_map(|index| controller_on_output(state, index))
        })
}

/// Always draw button labels regardless of SceneDetail rung because this is the only recovery path
/// when dwell is paused.
pub(super) fn push_dwell_controller(
    layers: &mut SceneLayers<'_>,
    state: &DesktopState,
    detail: SceneDetail,
) -> Option<DwellControllerMap> {
    let identity = dwell_controller_surface(state)?;
    let layout = controller_layout(state)?;
    let grid = OutputGrid::of(state, layout.output);
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::layers(layers, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    if let Some(heading) = layout.heading {
        let fitted = fitted_text(
            body_font(),
            &ui_text("Dwell clicking is paused"),
            heading.width,
        );
        push_text(
            layers.solids,
            grid,
            body_font(),
            &fitted,
            heading.x,
            heading.y,
            text_rgba(),
        );
    }
    if let Some(hint) = layout.hint.filter(|_| detail.draws_controls()) {
        let words = ui_text("Rest the pointer on Resume to click by resting again.");
        for (line, words) in wrapped_words(detail_font(), &words, hint.width, 2)
            .iter()
            .enumerate()
        {
            push_text(
                layers.solids,
                grid,
                detail_font(),
                words,
                hint.x,
                hint.y + line as i32 * detail_font().line_height,
                text_rgba(),
            );
        }
    }
    let look = panel_button_look();
    for (rectangle, label) in [
        (layout.resume, ui_text("Resume")),
        (layout.cancel, ui_text("Cancel")),
    ] {
        skin::button(
            &mut ScenePainter::solids(layers.solids, grid),
            &theme,
            area(rectangle),
            &look,
            skin::State::REST.hovered(rectangle.contains(state.pointer)),
        );
        push_button_label(layers.solids, grid, &label, rectangle, text_rgba());
        // The very rectangle drawn is the one claimed and the one answered,
        // so what a rest lands on is what the person sees.
        push_pointer_claim(ScenePainter::solids(layers.solids, grid), rectangle);
    }
    Some(DwellControllerMap {
        identity,
        panel: layout.panel,
        resume: layout.resume,
        cancel: layout.cancel,
    })
}
