use super::*;
use seeddesk_ui::appearance::skin;

/// What this desktop's own panel for displays, color and power calls itself, apart from the
/// Settings application.
pub(super) fn display_settings_title() -> &'static str {
    ui_static("Displays & Power")
}

/// The room the panel's title has before the first of the two page buttons beside it.
pub(super) fn display_settings_title_width(layout: &SettingsLayout) -> i32 {
    color_tab(layout).x - layout.title.x - 8
}

/// The button that leads to the open page's counterpart in Settings, as wide as its words.
pub(super) fn open_settings_button(layout: &SettingsLayout) -> Option<Rect> {
    let row = layout.open_settings?;
    let words = text_width(body_font(), ui_static("Open in Settings…"));
    Some(Rect {
        width: (words + status_label_padding() * 4).min(row.width),
        ..row
    })
}

fn push_open_settings_button(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    layout: &SettingsLayout,
    with_text: bool,
) {
    let Some(button) = open_settings_button(layout) else {
        return;
    };
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &shell_theme(),
        area(button),
        &plain_button_look(),
        skin::State::REST.hovered(button.contains(state.pointer)),
    );
    if with_text {
        push_button_label(
            elements,
            grid,
            ui_static("Open in Settings…"),
            button,
            text_rgba(),
        );
    }
}

/// Puts the panel away and shows `section` in Settings, where the same choices have more room.
pub(super) fn open_section_in_settings(
    state: &mut DesktopState,
    section: &'static str,
) -> DesktopAction {
    update_generation_state(state, |generation| generation.settings = None);
    let cancelled = cancel_color_import(state);
    let opening =
        activation::reach_application(state, SETTINGS_APPLICATION_ID, Some(section), None);
    desktop_actions([cancelled, opening])
}

/// Draws display settings and auto-lock controls: display properties (primary, bar, refresh, scale)
/// stay pending until Apply, while lock-after persists immediately and keep-awake reflects live
/// policy.
pub(super) fn push_settings(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    output: ShellOutput,
    state: &DesktopState,
    settings: &DisplaySettings,
    with_text: bool,
) {
    let Some(layout) = settings_layout(output) else {
        return;
    };
    let pointer = state.pointer;
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    if with_text {
        let title = if settings
            .displays
            .iter()
            .find(|display| display.enabled && display.primary)
            .is_some_and(|display| settings_layout(display.shell_output()).is_none())
        {
            ui_static("Choose a larger primary display")
        } else {
            display_settings_title()
        };
        push_text(
            elements,
            grid,
            heading_font(),
            &fitted_text(heading_font(), title, display_settings_title_width(&layout)),
            layout.title.x,
            layout.title.y + (layout.title.height - heading_font().line_height) / 2,
            text_rgba(),
        );
    }
    let color_page = generation_state(state).display_color.settings_page
        && !generation_state(state).power.settings_page;
    let color = color_tab(&layout);
    skin::tab(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(color),
        &plain_button_look(),
        skin::State::REST,
    );
    if with_text {
        push_text(
            elements,
            grid,
            body_font(),
            if color_page {
                ui_static("Displays")
            } else {
                ui_static("Color")
            },
            color.x + PAGE_TAB_INSET,
            color.y + 2,
            text_rgba(),
        );
    }
    let tab = power_tab(&layout);
    skin::tab(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(tab),
        &plain_button_look(),
        skin::State::REST,
    );
    let power_page = generation_state(state).power.settings_page;
    if with_text {
        push_text(
            elements,
            grid,
            body_font(),
            if power_page {
                ui_static("Displays")
            } else {
                ui_static("Power")
            },
            tab.x + PAGE_TAB_INSET,
            tab.y + 2,
            text_rgba(),
        );
    }
    if power_page {
        push_power_settings(elements, grid, state, &layout, with_text);
        return;
    }
    push_open_settings_button(elements, grid, state, &layout, with_text);
    if color_page {
        push_color_settings(elements, grid, state, &layout, settings, with_text);
        return;
    }
    skin::card(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.preview),
        &shell_look().rest(ink(panel_inset_rgba())),
        skin::State::REST,
    );
    push_settings_preview(elements, grid, &layout, settings, with_text);
    let label_y = |row: Rect| row.y + (row.height - body_font().line_height) / 2;
    let pending = settings.displays.get(settings.selected).copied();
    let display = settings_display(state, settings, settings.selected);
    let editable = display_settings_editable(state);
    let enabled = pending.is_some_and(|pending| pending.enabled);
    let enable_available = display_enable_available(state, settings);

    // Neither Primary nor Bar answers on the primary display (other bars only hide relative to it);
    // only Bar is dimmed so checked Primary reads as status rather than a reversible choice.
    let primary = pending.is_some_and(|pending| pending.primary);
    for (row, label, checked, dim) in [
        (
            layout.enabled,
            ui_static("Enabled"),
            enabled,
            !enable_available,
        ),
        (
            layout.display_primary,
            ui_static("Primary"),
            primary,
            !editable || !enabled,
        ),
        (
            layout.display_bar,
            ui_static("Menu bar"),
            pending.is_none_or(|pending| pending.bar),
            primary || !editable || !enabled,
        ),
        (
            layout.adaptive_sync,
            ui_static("Variable refresh"),
            pending.is_some_and(|pending| pending.adaptive_sync == DisplayAdaptiveSync::Fullscreen),
            !editable
                || !enabled
                || pending.is_some_and(|pending| pending.mirrored)
                || !display.is_some_and(adaptive_sync_available),
        ),
    ] {
        skin::menu_item(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(row),
            &row_hover_look(),
            skin::State::REST.hovered(
                !dim && (row != layout.display_primary || !primary) && row.contains(pointer),
            ),
        );
        skin::check_box(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(row_checkbox(row)),
            &check_box_look(),
            skin::State::REST.selected(checked).disabled(dim),
        );
        if with_text {
            push_text(
                elements,
                grid,
                body_font(),
                label,
                row.x,
                label_y(row),
                if dim {
                    panel_disabled_rgba()
                } else {
                    text_rgba()
                },
            );
        }
    }

    let (Some(pending), Some(display)) = (pending, display) else {
        return;
    };
    let refresh = refresh_choices(display, pending.mode);
    let resolutions = resolution_choices(display, pending.mode);
    let mirrored = settings.displays.iter().any(|display| display.mirrored);
    let scaled_mode = turned_mode(pending);
    for (row, label, value, steps_back, steps_forward, draggable) in [
        (
            layout.selected,
            ui_static("Display"),
            display_selection_label(settings),
            editable && settings.selected > 0,
            editable && settings.selected + 1 < settings.displays.len(),
            false,
        ),
        (
            layout.arrangement,
            ui_static("Use displays"),
            if mirrored {
                ui_static("Mirror primary")
            } else {
                ui_static("Extend desktop")
            }
            .to_owned(),
            editable && mirrored,
            editable
                && !mirrored
                && settings
                    .displays
                    .iter()
                    .filter(|display| display.enabled)
                    .count()
                    > 1,
            false,
        ),
        (
            layout.bar_edge,
            ui_static("Menu bar position"),
            pending.shown_bar_edge().label().to_owned(),
            editable && stepped_bar_edge(pending, false).is_some(),
            editable && stepped_bar_edge(pending, true).is_some(),
            false,
        ),
        (
            layout.resolution,
            ui_static("Resolution"),
            resolution_label(pending.mode),
            editable && stepped(&resolutions, pending.mode, false).is_some(),
            editable && stepped(&resolutions, pending.mode, true).is_some(),
            false,
        ),
        (
            layout.orientation,
            ui_static("Orientation"),
            orientation_label(pending.orientation).to_owned(),
            editable && stepped(&ORIENTATIONS, pending.orientation, false).is_some(),
            editable && stepped(&ORIENTATIONS, pending.orientation, true).is_some(),
            false,
        ),
        (
            layout.refresh,
            ui_static("Refresh"),
            refresh_label(pending.mode),
            editable && stepped(&refresh, pending.mode, false).is_some(),
            editable && stepped(&refresh, pending.mode, true).is_some(),
            false,
        ),
        (
            layout.scale,
            ui_static("Scale"),
            pending_scale_label(pending),
            editable
                && !pending.mirrored
                && stepped_scale(scaled_mode, pending.scale_percent, false).is_some(),
            editable
                && !pending.mirrored
                && stepped_scale(scaled_mode, pending.scale_percent, true).is_some(),
            editable && !pending.mirrored,
        ),
    ] {
        let (decrement, value_box, increment) = stepper_boxes(row);
        // A draggable value is a control, so it carries a control's face; the
        // refresh rate steps between advertised modes and only reads out.
        if draggable {
            let held = settings
                .scale_drag
                .is_some_and(|drag| drag.display == settings.selected);
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(value_box),
                &toggle_button_look(),
                skin::State::REST.hovered(held || value_box.contains(pointer)),
            );
        }
        for (box_rectangle, forward, enabled) in [
            (decrement, false, steps_back),
            (increment, true, steps_forward),
        ] {
            let hovered = enabled && box_rectangle.contains(pointer);
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(box_rectangle),
                &toggle_button_look(),
                skin::State::REST.disabled(!enabled).hovered(hovered),
            );
            push_arrow(
                elements,
                grid,
                box_rectangle.x + box_rectangle.width / 2,
                box_rectangle.y + box_rectangle.height / 2,
                forward,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
        if with_text {
            push_text(
                elements,
                grid,
                body_font(),
                label,
                row.x,
                label_y(row),
                text_rgba(),
            );
            push_button_label(elements, grid, &value, value_box, text_rgba());
        }
    }

    let lock_after = persistent_state(state).lock_after_seconds.0;
    let (decrement, value_box, increment) = stepper_boxes(layout.lock_after);
    for (box_rectangle, forward, enabled) in [
        (
            decrement,
            false,
            stepped_lock_after(lock_after, false).is_some(),
        ),
        (
            increment,
            true,
            stepped_lock_after(lock_after, true).is_some(),
        ),
    ] {
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(box_rectangle),
            &toggle_button_look(),
            skin::State::REST.hovered(enabled && box_rectangle.contains(pointer)),
        );
        push_arrow(
            elements,
            grid,
            box_rectangle.x + box_rectangle.width / 2,
            box_rectangle.y + box_rectangle.height / 2,
            forward,
            if enabled {
                text_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
    }
    if with_text {
        push_text(
            elements,
            grid,
            body_font(),
            ui_static("Lock after"),
            layout.lock_after.x,
            label_y(layout.lock_after),
            text_rgba(),
        );
        push_button_label(
            elements,
            grid,
            &lock_after_label(lock_after),
            value_box,
            text_rgba(),
        );
        let (held, explanation) = idle_inhibitor_status(state);
        let held = fitted_text(detail_font(), &held, layout.inhibit_status.width);
        push_text(
            elements,
            grid,
            detail_font(),
            &held,
            layout.inhibit_status.x,
            layout.inhibit_status.y,
            if automatic_idle_inhibited(state) {
                seed_rgba()
            } else {
                panel_disabled_rgba()
            },
        );
        push_text(
            elements,
            grid,
            detail_font(),
            explanation,
            layout.inhibit_status.x,
            layout.inhibit_status.y + detail_font().line_height,
            panel_disabled_rgba(),
        );
    }

    if with_text {
        if let Some(status) = display_settings_status(state, settings) {
            push_text(
                elements,
                grid,
                detail_font(),
                &fitted_text(detail_font(), status, layout.display_status.width),
                layout.display_status.x,
                label_y(layout.display_status),
                text_rgba(),
            );
        }
    }
    let applicable = applicable_configuration(state, settings).is_some();
    for (button, label, enabled) in [
        (layout.apply, ui_static("Apply"), applicable),
        (layout.close, ui_static("Close"), true),
    ] {
        let hovered = enabled && button.contains(pointer);
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(button),
            &toggle_button_look().edge(edge_width(), ink(panel_edge_rgba())),
            skin::State::REST.disabled(!enabled).hovered(hovered),
        );
        if with_text {
            push_button_label(
                elements,
                grid,
                label,
                button,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
}

const SETTINGS_PREVIEW_BAR: i32 = 3;
const SETTINGS_PREVIEW_BAR_INSET: i32 = 3;

/// Draws the pending layout inside the panel's preview box: one tile per
/// display, the selected one filled and the primary one outlined in the seed
/// color, each labelled with its number and the resolution it is set to.
pub(super) fn push_settings_preview(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    layout: &SettingsLayout,
    settings: &DisplaySettings,
    with_text: bool,
) {
    if settings
        .displays
        .iter()
        .any(|display| display.enabled && display.mirrored)
    {
        if with_text {
            let primary = settings
                .displays
                .iter()
                .position(|display| display.primary)
                .unwrap_or(0)
                + 1;
            push_centered_text(
                elements,
                grid,
                body_font(),
                &format!("Sharing display {primary} on all displays"),
                layout.preview,
                layout.preview.y + 6,
                text_rgba(),
            );
            push_centered_text(
                elements,
                grid,
                detail_font(),
                ui_static("The image fits each screen without stretching."),
                layout.preview,
                layout.preview.y + 28,
                panel_disabled_rgba(),
            );
        }
        return;
    }
    let enabled = enabled_pending_rectangles(&settings.displays);
    let rectangles = enabled
        .iter()
        .map(|(_, rectangle)| *rectangle)
        .collect::<Vec<_>>();
    let Some(map) = preview_map(layout.preview, &rectangles) else {
        return;
    };
    for (index, rectangle) in enabled {
        let tile = map.tile(rectangle);
        let pending = settings.displays[index];
        skin::card(
            &mut ScenePainter::solids(elements, grid),
            &shell_theme(),
            area(tile),
            &display_tile_look(pending.primary),
            skin::State::REST.selected(index == settings.selected),
        );
        if pending.bar {
            // Where the bar stands on the display, drawn just inside the
            // tile's outline so moving it is seen before it is applied.
            let inside = Rect {
                x: tile.x + SETTINGS_PREVIEW_BAR_INSET,
                y: tile.y + SETTINGS_PREVIEW_BAR_INSET,
                width: tile.width - SETTINGS_PREVIEW_BAR_INSET * 2,
                height: tile.height - SETTINGS_PREVIEW_BAR_INSET * 2,
            };
            if inside.width > SETTINGS_PREVIEW_BAR && inside.height > SETTINGS_PREVIEW_BAR {
                push_solid(
                    elements,
                    pending.shown_bar_edge().strip(inside, SETTINGS_PREVIEW_BAR),
                    tray_icon_rgba(),
                    false,
                );
            }
        }
        if !with_text {
            continue;
        }
        let top = tile.y + (tile.height - body_font().line_height * 2) / 2;
        push_centered_text(
            elements,
            grid,
            body_font(),
            &(index + 1).to_string(),
            tile,
            top,
            text_rgba(),
        );
        push_centered_text(
            elements,
            grid,
            body_font(),
            &resolution_label(pending.mode),
            tile,
            top + body_font().line_height,
            text_rgba(),
        );
    }
}
