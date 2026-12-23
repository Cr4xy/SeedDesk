use super::*;
use seeddesk_ui::appearance::skin;

/// The exact complement of an arbitrary bounded span union inside one output.
/// Rectangles begin and end at sweep events; within each horizontal slab the
/// active x intervals are merged and every gap becomes one veil element.
pub(super) fn widget_veil_rectangles(
    region: &WidgetRegion,
    output: Rect,
) -> Option<Vec<SceneRect>> {
    let bounds = SceneRect::from_logical(output);
    let mut events = Vec::new();
    for (id, span) in region.spans.iter().enumerate() {
        let Some(rectangle) = clipped_scene_rectangle(span.rectangle, bounds) else {
            continue;
        };
        events.push((rectangle.y, true, id, rectangle.x, rectangle.right() as i32));
        events.push((rectangle.bottom() as i32, false, id, 0, 0));
    }
    events.sort_by_key(|event| event.0);
    let mut active = BTreeMap::<usize, (i32, i32)>::new();
    let mut rectangles = Vec::new();
    let mut at = bounds.y;
    let mut index = 0usize;
    while at < bounds.bottom() as i32 {
        let next = events
            .get(index)
            .map_or(bounds.bottom() as i32, |event| event.0)
            .clamp(at, bounds.bottom() as i32);
        if next > at {
            let mut intervals = active.values().copied().collect::<Vec<_>>();
            intervals.sort_unstable();
            let mut x = bounds.x;
            for (left, right) in intervals {
                let left = left.clamp(bounds.x, bounds.right() as i32);
                let right = right.clamp(bounds.x, bounds.right() as i32);
                if left > x {
                    rectangles.push(SceneRect {
                        x,
                        y: at,
                        width: left - x,
                        height: next - at,
                    });
                }
                x = x.max(right);
            }
            if x < bounds.right() as i32 {
                rectangles.push(SceneRect {
                    x,
                    y: at,
                    width: bounds.right() as i32 - x,
                    height: next - at,
                });
            }
            if rectangles.len() > WIDGET_PICK_MAX_EXACT_ELEMENTS {
                return None;
            }
        }
        at = next;
        while events.get(index).is_some_and(|event| event.0 == at) {
            let (_, starting, id, left, right) = events[index];
            if starting {
                active.insert(id, (left, right));
            } else {
                active.remove(&id);
            }
            index += 1;
        }
        if index == events.len() && at == bounds.bottom() as i32 {
            break;
        }
    }
    Some(rectangles)
}

pub(super) fn push_scene_rectangle(
    elements: &mut Vec<SolidSceneElement>,
    rectangle: SceneRect,
    rgba: [u8; 4],
) {
    if rectangle.width > 0 && rectangle.height > 0 && rgba[3] > 0 {
        elements.push(SolidSceneElement {
            rectangle,
            rgba,
            pointer_opaque: false,
        });
    }
}

pub(super) fn widget_region_bounds(region: &WidgetRegion) -> Option<SceneRect> {
    let first = region.spans.first()?.rectangle;
    let (left, top, right, bottom) = region.spans.iter().skip(1).fold(
        (
            i64::from(first.x),
            i64::from(first.y),
            first.right(),
            first.bottom(),
        ),
        |(left, top, right, bottom), span| {
            (
                left.min(i64::from(span.rectangle.x)),
                top.min(i64::from(span.rectangle.y)),
                right.max(span.rectangle.right()),
                bottom.max(span.rectangle.bottom()),
            )
        },
    );
    Some(SceneRect {
        x: i32::try_from(left).ok()?,
        y: i32::try_from(top).ok()?,
        width: i32::try_from(right - left).ok()?,
        height: i32::try_from(bottom - top).ok()?,
    })
}

/// Draws the modal picker above all panels/windows and claims every output whole so confirming
/// presses reach generation policy only.
/// Leaves the selected region bright via the exact complement veil, with a caption distinguishing
/// coincident hierarchy levels while scrolling.
pub(super) fn push_widget_picker(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    picker: &WidgetPicker,
    detail: SceneDetail,
) {
    let Some(selected) = picker.inspection.nodes.get(picker.selected) else {
        return;
    };
    let show_selection = picker.purpose == DesktopPickerPurpose::Widget || picker.window.is_some();
    let mut exact_room = WIDGET_PICK_MAX_EXACT_ELEMENTS;
    let mut coarse = false;
    let theme = shell_theme();
    for (index, output) in state.outputs.iter().copied().enumerate() {
        let grid = OutputGrid::of(state, index);
        if picker.purpose == DesktopPickerPurpose::WindowControl {
            // The whole display participates in choosing the target,
            // including the opening left clear over the chosen window.
            shown_text::record_dialog(output, elements.len());
        }
        push_pointer_claim(ScenePainter::solids(elements, grid), output);
        let bounds = SceneRect::from_logical(output);
        let clipped = WidgetRegion {
            spans: if show_selection {
                selected
                    .region
                    .spans
                    .iter()
                    .filter_map(|span| {
                        Some(WidgetSpan {
                            rectangle: clipped_scene_rectangle(span.rectangle, bounds)?,
                            coverage: span.coverage,
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            },
        };
        let exact_veil = widget_veil_rectangles(&clipped, output);
        let exact_elements = exact_veil.as_ref().map_or(usize::MAX, |veil| {
            veil.len().saturating_add(clipped.spans.len())
        });
        let shown = if exact_elements <= exact_room {
            exact_room -= exact_elements;
            clipped
        } else {
            coarse = coarse || !clipped.spans.is_empty();
            WidgetRegion {
                spans: widget_region_bounds(&clipped)
                    .map(|rectangle| WidgetSpan {
                        rectangle,
                        coverage: u8::MAX,
                    })
                    .into_iter()
                    .collect(),
            }
        };
        // The veil and the region are cut exactly round the widget, on the
        // scene grid the program's region was measured on.
        let veil = widget_veil_rectangles(&shown, output).unwrap_or_else(|| vec![bounds]);
        let mut painter = GridPainter::new(elements, grid);
        let dim = veil_look(widget_pick_veil_rgba());
        for rectangle in veil {
            skin::veil(
                &mut painter,
                &theme,
                grid_area(rectangle),
                &dim,
                skin::State::REST,
            );
        }
        for span in &shown.spans {
            let coverage = u16::from(span.coverage);
            let mut rgba = theme
                .palette
                .shell
                .widget_pick_region
                .premultiplied()
                .map(|channel| {
                    u8::try_from(u16::from(channel) * coverage / 255).unwrap_or(u8::MAX)
                });
            rgba[3] = rgba[3].max(1);
            skin::veil(
                &mut painter,
                &theme,
                grid_area(span.rectangle),
                &picked_region_look(rgba),
                skin::State::REST.selected(true),
            );
        }
    }
    if !detail.draws_controls() {
        return;
    }
    let Some((output_index, output)) = state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .find(|(_, output)| output.contains(state.pointer))
    else {
        return;
    };
    let caption = widget_picker_caption(picker, &selected.label, coarse);
    let caption = fitted_text(body_font(), &caption, output.width.saturating_sub(24));
    let width = text_width(body_font(), &caption) + WIDGET_PICK_CAPTION_PADDING * 2;
    let height = body_font().line_height + WIDGET_PICK_CAPTION_PADDING * 2;
    let pointer_x = state.pointer.x.round() as i32;
    let pointer_y = state.pointer.y.round() as i32;
    let mut x = pointer_x + WIDGET_PICK_CAPTION_GAP;
    let mut y = pointer_y + WIDGET_PICK_CAPTION_GAP;
    if x + width > output.right() - 4 {
        x = pointer_x - WIDGET_PICK_CAPTION_GAP - width;
    }
    if y + height > output.bottom() - 4 {
        y = pointer_y - WIDGET_PICK_CAPTION_GAP - height;
    }
    let panel = Rect {
        x: x.clamp(output.x + 4, (output.right() - width - 4).max(output.x + 4)),
        y: y.clamp(
            output.y + 4,
            (output.bottom() - height - 4).max(output.y + 4),
        ),
        width,
        height,
    };
    let theme = shell_theme();
    skin::tooltip(
        &mut ScenePainter::solids(elements, OutputGrid::of(state, output_index)),
        &theme,
        area(panel),
        &plate_look(
            theme.palette.shell.widget_pick_caption.premultiplied(),
            theme.palette.shell.widget_pick_caption_edge.premultiplied(),
            Rounding::Medium,
            Lift::Popup,
        ),
    );
    push_text(
        elements,
        OutputGrid::of(state, output_index),
        body_font(),
        &caption,
        panel.x + WIDGET_PICK_CAPTION_PADDING,
        panel.y + WIDGET_PICK_CAPTION_PADDING,
        text_rgba(),
    );
}

/// The caption the picker shows beside the pointer. A whole-window pick
/// says what clicking the highlighted window does, which depends on who
/// asked for the pick; a widget pick names the widget and its level.
pub(super) fn widget_picker_caption(picker: &WidgetPicker, label: &str, coarse: bool) -> String {
    match picker.purpose {
        DesktopPickerPurpose::Widget => format!(
            "{} · {} / {}{} · wheel or ↑↓",
            label,
            picker.selected + 1,
            picker.inspection.nodes.len(),
            if coarse { " · coarse highlight" } else { "" }
        ),
        _ if picker.window.is_none() => ui_static("Point at a window · Esc cancels").to_owned(),
        DesktopPickerPurpose::WindowProcess => {
            ui_static("Click this window to find its process · Esc cancels").to_owned()
        }
        DesktopPickerPurpose::WindowControl => {
            ui_static("Click this window to let the chat control it · Esc cancels").to_owned()
        }
    }
}

/// Draws the snipping veil, bright selection, and target toolbar; claims every screen whole (bright
/// selection included) so no click reaches underlying windows or shell surfaces.
pub(super) fn push_snip(
    mut scene: SceneLayers<'_>,
    state: &DesktopState,
    snip: &Snip,
    detail: SceneDetail,
) {
    let grids = snip
        .outputs
        .iter()
        .map(|output| grid_over(state, *output))
        .collect::<Vec<_>>();
    for grid in &grids {
        // The toolbar disappears during a drag. The selection and the
        // pixels inside it still belong to the tool on every display.
        shown_text::record_dialog(grid.output, scene.solids.len());
        push_pointer_claim(ScenePainter::solids(scene.solids, *grid), grid.output);
    }
    let selection = snip_target(state, snip);
    match selection {
        Some(selection) => push_snip_veil(scene.solids, selection, &grids),
        None => {
            for grid in &grids {
                push_veil(scene.solids, *grid, grid.output, snip_veil_rgba(), false);
            }
        }
    }
    if let Some(selection) = selection {
        push_snip_outline(
            scene.solids,
            OutputGrid::of(state, snip.output),
            selection,
            &snip.outputs,
        );
    }
    push_snip_toolbar(
        &mut scene,
        OutputGrid::of(state, snip.output),
        state,
        snip,
        detail.draws_controls(),
    );
}

/// Dim unreached outputs with one static rect so drags on another screen do not repaint them.
pub(super) fn push_snip_veil(
    elements: &mut Vec<SolidSceneElement>,
    selection: Rect,
    outputs: &[OutputGrid],
) {
    for grid in outputs.iter().copied() {
        let output = grid.output;
        let mut band = |x: i32, y: i32, right: i32, bottom: i32| {
            if right > x && bottom > y {
                push_veil(
                    elements,
                    grid,
                    Rect {
                        x,
                        y,
                        width: right - x,
                        height: bottom - y,
                    },
                    snip_veil_rgba(),
                    false,
                );
            }
        };
        let top = selection.y.max(output.y);
        let bottom = selection.bottom().min(output.bottom());
        let left = selection.x.max(output.x);
        let right = selection.right().min(output.right());
        if right <= left || bottom <= top {
            band(output.x, output.y, output.right(), output.bottom());
            continue;
        }
        band(output.x, output.y, output.right(), top);
        band(output.x, bottom, output.right(), output.bottom());
        band(output.x, top, left, bottom);
        band(right, top, output.right(), bottom);
    }
}

/// Outlines the selection, drawn inside its own edges so the frame around a
/// snip of a whole screen is still on that screen, and clipped to the outputs
/// so a selection reaching a desktop edge loses only what left it.
pub(super) fn push_snip_outline(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    selection: Rect,
    outputs: &[Rect],
) {
    push_capture_outline(
        elements,
        grid,
        selection,
        shell_shape().outline,
        seed_rgba(),
        outputs,
    );
}

/// Drawn outside the recorded region so the compositor does not burn the frame into the recording.
pub(super) fn push_recording_frame(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    region: Rect,
    outputs: &[Rect],
) {
    let start = elements.len();
    push_capture_outline(
        elements,
        grid,
        recording_frame_outer(region),
        RECORDING_FRAME_THICKNESS,
        recording_rgba(),
        outputs,
    );
    // The only visible band of a whole-screen recording may be on
    // the neighbouring display. Mark exactly the outputs it reaches.
    for output in outputs {
        if elements[start..]
            .iter()
            .any(|band| band.rectangle.intersects(*output))
        {
            shown_text::record_dialog(*output, start);
        }
    }
}

pub(super) fn recording_frame_outer(region: Rect) -> Rect {
    let reach = RECORDING_FRAME_GAP + RECORDING_FRAME_THICKNESS;
    Rect {
        x: region.x - reach,
        y: region.y - reach,
        width: region.width + 2 * reach,
        height: region.height + 2 * reach,
    }
}

/// Draws recording quality, audio consent, and optional camera inset rows; omitted entirely in
/// picture mode rather than disabled, so greyed controls strictly indicate unavailable audio
/// hardware.
pub(super) fn push_snip_recording_controls(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    state: &DesktopState,
    snip: &Snip,
    pointer: Point,
    recording: &SnipRecordingLayout,
    with_text: bool,
) {
    let theme = shell_theme();
    let look = toggle_button_look();
    for (quality, box_rectangle) in RecordingQuality::ALL.into_iter().zip(recording.qualities) {
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &look,
            skin::State::REST
                .selected(quality == snip.quality)
                .hovered(box_rectangle.contains(pointer)),
        );
        if with_text {
            push_button_label(
                scene.solids,
                grid,
                quality.label(),
                box_rectangle,
                text_rgba(),
            );
        }
    }
    let sources = sound::capture_sources();
    let microphone_available = microphone_capture_available(&sources);
    let system_available = system_capture_available(&sources);
    for (box_rectangle, available, selected, label) in [
        (
            recording.microphone,
            microphone_available || snip.microphone,
            snip.microphone,
            if snip.microphone && !microphone_available {
                ui_static("[x] M Mic (unavailable)")
            } else if !sources.server_checked {
                ui_static("M Mic (checking…)")
            } else if !sources.server_available {
                ui_static("M Mic (no sound server)")
            } else if !sources.microphone_known {
                ui_static("M Mic (checking…)")
            } else if sources.microphone.is_none() {
                ui_static("M Mic (no default input)")
            } else if snip.microphone && sources.microphone_muted == Some(true) {
                ui_static("[x] M Microphone (muted)")
            } else if sources.microphone_muted == Some(true) {
                ui_static("[ ] M Microphone (muted)")
            } else if snip.microphone {
                ui_static("[x] M Microphone")
            } else {
                ui_static("[ ] M Microphone")
            },
        ),
        (
            recording.system,
            system_available || snip.system,
            snip.system,
            if snip.system && !system_available {
                ui_static("[x] S System (unavailable)")
            } else if !sources.server_checked {
                ui_static("S System (checking…)")
            } else if !sources.server_available {
                ui_static("S System (no sound server)")
            } else if !sources.system_known {
                ui_static("S System (checking…)")
            } else if sources.system.is_none() {
                ui_static("S System (output has no monitor)")
            } else if snip.system {
                ui_static("[x] S System audio")
            } else {
                ui_static("[ ] S System audio")
            },
        ),
    ] {
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &look,
            skin::State::REST
                .disabled(!available)
                .selected(selected)
                .hovered(box_rectangle.contains(pointer)),
        );
        if with_text {
            push_button_label(scene.solids, grid, label, box_rectangle, text_rgba());
        }
    }
    if let Some(box_rectangle) = recording.camera {
        let available = camera_capture_available(state);
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &look,
            skin::State::REST
                .disabled(!available && !snip.camera)
                .selected(snip.camera)
                .hovered(box_rectangle.contains(pointer)),
        );
        if with_text {
            let label = match (snip.camera, available) {
                (true, false) => ui_static("[x] C Camera (unavailable)"),
                (true, true) => ui_static("[x] C Camera"),
                (false, _) => ui_static("[ ] C Camera"),
            };
            push_button_label(scene.solids, grid, label, box_rectangle, text_rgba());
        }
    }
}

pub(super) fn push_snip_toolbar(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    state: &DesktopState,
    snip: &Snip,
    with_text: bool,
) {
    let Some(layout) = snip_layout(state, snip) else {
        return;
    };
    let pointer = state.pointer;
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    let look = toggle_button_look();
    for (mode, box_rectangle) in SnipMode::ALL.into_iter().zip(layout.modes) {
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &look,
            skin::State::REST
                .selected(mode == snip.mode)
                .hovered(box_rectangle.contains(pointer)),
        );
        if with_text {
            push_button_label(scene.solids, grid, mode.label(), box_rectangle, text_rgba());
        }
    }
    for (kind, box_rectangle) in SnipKind::ALL.into_iter().zip(layout.kinds) {
        skin::button(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(box_rectangle),
            &look,
            skin::State::REST
                .selected(kind == snip.kind)
                .hovered(box_rectangle.contains(pointer)),
        );
        if with_text {
            push_button_label(scene.solids, grid, kind.label(), box_rectangle, text_rgba());
        }
    }
    if let Some(recording) = &layout.recording {
        push_snip_recording_controls(scene, grid, state, snip, pointer, recording, with_text);
    }
    skin::button(
        &mut ScenePainter::solids(scene.solids, grid),
        &theme,
        area(layout.cancel),
        &look,
        skin::State::REST.hovered(layout.cancel.contains(pointer)),
    );
    if with_text {
        push_button_label(
            scene.solids,
            grid,
            SNIP_CANCEL_LABEL,
            layout.cancel,
            text_rgba(),
        );
        // Status updates on every pointer motion; coverage runs produced 2000 elements whose
        // changing count shifted later indices and triggered full-shell repaints.
        // Rendering as one cached image with a fixed-width numeric column keeps element count
        // constant and surrounding words static.
        push_snip_status(
            scene,
            grid,
            &snip_status(state, snip),
            layout.status,
            layout.status.y,
        );
        let hint = fitted_text(body_font(), snip.mode.hint(snip.kind), layout.hint.width);
        push_centered_text(
            scene.solids,
            grid,
            body_font(),
            &hint,
            layout.hint,
            layout.hint.y,
            calendar_heading_rgba(),
        );
    }
}

pub(super) const WARNINGS_DRAW: WidgetSite = widget_site!(Draw);

/// App rows are clickable buttons (routing to the app) while non-app rows are plain text unless
/// actionable (e.g., Rust update opens a terminal); under budget pressure, secondary readings and
/// app icons shed before row names.
/// Names, readings, and icons use cached images when allowed (see
/// SceneDetail::draws_labels_as_images) so wheel scrolling moves one textured quad per line instead
/// of thousands of coverage rectangles.
pub(super) fn push_warning_window(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    layout: &WarningWindowLayout,
    warnings: &[Warning],
    pointer: Point,
    detail: SceneDetail,
) {
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::layers(scene, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    if detail.draws_controls() {
        let label = ui_format(
            "Warnings ({count})",
            &[("count", &warnings.len().to_string())],
        );
        push_label(
            scene,
            grid,
            heading_font(),
            &fitted_text(heading_font(), &label, layout.title.width),
            layout.title.x,
            layout.title.y + (layout.title.height - heading_font().line_height) / 2,
            text_rgba(),
        );
    }
    let applications = catalog_applications();
    let (row_look, close_look) = (
        menu_row_look().mark(ink(warning_rgba())),
        hover_look(panel_control_hover_rgba()),
    );
    let rule_look = shell_look().rest(ink(panel_edge_rgba()));
    for row in &layout.rows {
        let mut painter = ScenePainter::solids(scene.solids, grid);
        // Only a row that opens something lights up under the pointer. A
        // reading that lit up would be promising a press that does nothing.
        skin::menu_item(
            &mut painter,
            &theme,
            area(row.rectangle),
            &row_look,
            skin::State::REST.hovered(
                !warning_controls_blocked(pointer)
                    && row.rectangle.contains(pointer)
                    && warnings
                        .get(row.warning)
                        .is_some_and(|warning| warning_row_answers_press(warning, &applications)),
            ),
        );
        skin::button(
            &mut painter,
            &theme,
            area(row.close),
            &close_look,
            skin::State::REST
                .hovered(!warning_controls_blocked(pointer) && row.close.contains(pointer)),
        );
        skin::menu_marker(
            &mut painter,
            &theme,
            area(Rect {
                width: shell_metric(|s| s.warning_window_row_mark_width),
                ..row.rectangle
            }),
            &row_look,
        );
        skin::menu_separator(
            &mut painter,
            &theme,
            area(Rect {
                y: row.rectangle.bottom() - 1,
                height: 1,
                ..row.rectangle
            }),
            &rule_look,
        );
        let Some(warning) = warnings.get(row.warning) else {
            continue;
        };
        if let Some(square) = row.icon.filter(|_| detail.draws_program_detail()) {
            push_warning_application_mark(scene, grid, square, warning);
        }
        if detail.draws_entry_names() {
            let lines = wrapped_words(body_font(), &warning.title, row.title.width, usize::MAX);
            for (line, text) in lines.iter().enumerate() {
                push_label(
                    scene,
                    grid,
                    body_font(),
                    text,
                    row.title.x,
                    row.title.y + line as i32 * body_font().line_height,
                    text_rgba(),
                );
            }
        }
        if detail.draws_program_detail() && !warning.detail.is_empty() {
            let lines = wrapped_words(detail_font(), &warning.detail, row.detail.width, usize::MAX);
            for (line, text) in lines.iter().enumerate() {
                push_label(
                    scene,
                    grid,
                    detail_font(),
                    text,
                    row.detail.x,
                    row.detail.y + line as i32 * detail_font().line_height,
                    calendar_heading_rgba(),
                );
            }
        }
        if detail.draws_controls() && row.close.width > 0 {
            push_title_mark(
                scene.solids,
                grid,
                row.close,
                TitleMark::Close,
                tray_icon_rgba(),
            );
        }
    }
    if let Some((track, thumb)) = layout.scrollbar {
        skin::scrollbar(
            &mut ScenePainter::solids(scene.solids, grid),
            &theme,
            area(track),
            area(thumb),
            &scrollbar_look(),
            skin::State::REST.pressed(row_scroll_thumb_held(RowScrollView::WarningWindow)),
        );
    }
    for rectangle in inactive_warning_controls() {
        push_veil(scene.solids, grid, rectangle, settling_veil_rgba(), false);
    }
}

/// Draws the app icon from the current catalog; an app that left the catalog since the collector
/// snapshot falls back to the same generic mark as an iconless app.
pub(super) fn push_warning_application_mark(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    square: Rect,
    warning: &Warning,
) {
    let applications = catalog_applications();
    let mark = warning
        .application
        .as_deref()
        .and_then(|id| applications.iter().find(|application| application.id == id))
        .map_or(WindowMark::Art(WindowIcon::Plain), catalog_window_mark);
    if let Some(picture) = mark_picture(&mark, mark_device_size(grid, square)) {
        push_program_picture(scene, grid, square, &picture);
        return;
    }
    push_window_icon(
        scene.solids,
        grid,
        Rect {
            x: square.x + (square.width - window_icon_width()) / 2,
            y: square.y + (square.height - window_icon_height()) / 2,
            width: window_icon_width(),
            height: window_icon_height(),
        },
        WindowIcon::Plain,
        warning_rgba(),
    );
}

/// Splits the drag status line into static lead/trail and dynamic reading so pointer-rate updates
/// only re-emit the changing figures.
pub(super) struct SnipStatus {
    pub(super) lead: String,
    /// The figures themselves, empty on a line that reads nothing.
    pub(super) reading: String,
    /// Measured for column width instead of the live reading; because shell font digits share the
    /// same advance, sizing from the max desktop reading prevents column jitter during drags.
    pub(super) widest_reading: String,
    pub(super) trail: String,
}

impl SnipStatus {
    pub(super) fn line(&self) -> String {
        format!("{}{}{}", self.lead, self.reading, self.trail)
    }

    pub(super) fn plain(words: &str) -> Self {
        Self {
            lead: words.to_owned(),
            reading: String::new(),
            widest_reading: String::new(),
            trail: String::new(),
        }
    }
}

/// One rectangle as the toolbar reads it out. Both readings of a status line
/// come through here, so the widest one a place can hold is measured in
/// exactly the shape the live one is written in.
pub(super) fn snip_reading(width: i32, height: i32) -> String {
    format!("{width}×{height}")
}

pub(super) fn snip_status(state: &DesktopState, snip: &Snip) -> SnipStatus {
    let Some(region) = snip_target(state, snip) else {
        return SnipStatus::plain(match snip.mode {
            SnipMode::Region => ui_static("Drag to choose a source"),
            SnipMode::Window => ui_static("Point at a window; Enter uses the focused window"),
            SnipMode::Screen => ui_static("Point at a display"),
            SnipMode::Everything => ui_static("All displays"),
        });
    };
    // Whatever the tool is pointed at lies inside the desktop, so the widest
    // reading is the one the whole desktop produces.
    let bounds = desktop_bounds(&state.outputs).unwrap_or(region);
    if snip.kind == SnipKind::Picture {
        return SnipStatus {
            lead: ui_static("PNG picture · ").to_owned(),
            reading: snip_reading(region.width, region.height),
            widest_reading: snip_reading(bounds.width, bounds.height),
            trail: ui_static(" logical pixels").to_owned(),
        };
    }
    let scale = recording_scale(state, region, snip.quality);
    let (width, height) = capture_device_size(region, scale);
    // Recordings use at most the finest scale among intersected displays, so full desktop bounds at
    // the global finest scale upper-bounds every region's widest reading.
    let finest = state
        .displays
        .iter()
        .map(|display| display.scale_percent)
        .max()
        .unwrap_or(MIN_DISPLAY_SCALE_PERCENT);
    let (widest_width, widest_height) = capture_device_size(bounds, finest);
    SnipStatus {
        lead: String::new(),
        reading: snip_reading(width, height),
        widest_reading: snip_reading(widest_width, widest_height),
        trail: format!(
            " @ {} fps · {}",
            snip.quality.frames_per_second(),
            match snip.quality {
                RecordingQuality::Smaller => ui_static("smaller file"),
                RecordingQuality::Balanced => "balanced",
                RecordingQuality::High => ui_static("high quality"),
            }
        ),
    }
}

/// Render the changing reading as one fixed-column raster image so drags do not shift or repaint
/// surrounding solids.
pub(super) fn push_snip_status(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    status: &SnipStatus,
    area: Rect,
    y: i32,
) {
    if y < area.y || y + body_font().line_height > area.bottom() {
        return;
    }
    let lead = text_width(body_font(), &status.lead);
    let trail = text_width(body_font(), &status.trail);
    let reading = text_width(body_font(), &status.reading);
    let column = text_width(body_font(), &status.widest_reading).max(reading);
    let total = lead + column + trail;
    if total > area.width {
        let fitted = fitted_text(body_font(), &status.line(), area.width);
        push_centered_text(
            scene.solids,
            grid,
            body_font(),
            &fitted,
            area,
            y,
            text_rgba(),
        );
        return;
    }
    let x = area.x + (area.width - total) / 2;
    push_text(
        scene.solids,
        grid,
        body_font(),
        &status.lead,
        x,
        y,
        text_rgba(),
    );
    push_label(
        scene,
        grid,
        body_font(),
        &status.reading,
        x + lead + (column - reading) / 2,
        y,
        text_rgba(),
    );
    push_text(
        scene.solids,
        grid,
        body_font(),
        &status.trail,
        x + lead + column,
        y,
        text_rgba(),
    );
}

pub(super) const CALENDAR_DRAW: WidgetSite = widget_site!(Draw);

/// Draws the calendar: the month on view between the two arrows that step it,
/// the weekday headings starting at Monday, and six rows of day cells the
/// months either side fill out. Today's cell — the date the bar clock reads —
/// is armed like the shell's other current things. Only the arrows answer a
/// press, so only they wear a control's face.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_calendar(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    output: ShellOutput,
    calendar: Calendar,
    focus: u8,
    clock: Option<WallClockTime>,
    pointer: Point,
    with_text: bool,
) {
    let Some(layout) = calendar_layout(output) else {
        return;
    };
    let theme = shell_theme();
    skin::popup(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(layout.panel),
        &panel_look(),
    );
    let look = toggle_button_look();
    skin::button(
        &mut ScenePainter::solids(elements, grid),
        &theme,
        area(layout.settings),
        &look,
        skin::State::REST.hovered(layout.settings.contains(pointer)),
    );
    if with_text {
        push_button_label(
            elements,
            grid,
            &ui_text("Calendar settings"),
            layout.settings,
            text_rgba(),
        );
    }
    for (box_rectangle, forward) in [(layout.previous, false), (layout.next, true)] {
        let enabled = stepped_month(calendar.year, calendar.month, forward).is_some();
        let hovered = enabled && box_rectangle.contains(pointer);
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(box_rectangle),
            &look,
            skin::State::REST.hovered(hovered),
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
    if let Some(control) = [layout.previous, layout.next, layout.settings].get(usize::from(focus)) {
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(*control),
            &keyboard_focus_look(),
            skin::State::REST.focused(true),
        );
    }
    if with_text {
        push_button_label(
            elements,
            grid,
            &locale_month_label(calendar.year, calendar.month),
            layout.title,
            text_rgba(),
        );
        for (column, name) in locale_weekdays().iter().enumerate() {
            let heading = calendar_column(
                layout.weekdays,
                i32::try_from(column).expect("a weekday column fits i32"),
            );
            push_centered_text(
                elements,
                grid,
                body_font(),
                name,
                heading,
                heading.y + (heading.height - body_font().line_height) / 2,
                calendar_heading_rgba(),
            );
        }
    }
    if with_text && locale_preferences().week_numbers() {
        for (row, number) in locale_weeks().iter().enumerate() {
            let rect = Rect {
                x: layout.grid.x - 34,
                y: layout.grid.y + (row as i32) * calendar_cell_height(),
                width: 32,
                height: calendar_cell_height(),
            };
            push_button_label(elements, grid, number, rect, calendar_heading_rgba());
        }
    }
    for (index, day) in calendar_days_from(
        calendar.year,
        calendar.month,
        locale_preferences().first_day(),
    )
    .into_iter()
    .enumerate()
    {
        let Some(day) = day else {
            continue;
        };
        let cell = calendar_cell(
            layout.grid,
            i32::try_from(index).expect("a day cell index fits i32"),
        );
        skin::button(
            &mut ScenePainter::solids(elements, grid),
            &theme,
            area(cell),
            &today_look(),
            skin::State::REST.selected(clock.is_some_and(|time| {
                (time.year, time.month, time.day) == (day.year, day.month, day.day)
            })),
        );
        if with_text {
            push_centered_text(
                elements,
                grid,
                body_font(),
                &day.day.to_string(),
                cell,
                cell.y + (cell.height - body_font().line_height) / 2,
                if day.inside {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
}

/// The programs that ask for the screen to stay on, and a running recording, by name.
pub(super) fn idle_inhibitor_sources(state: &DesktopState) -> Vec<String> {
    let mut sources = BTreeSet::new();
    for application_id in state
        .idle_inhibitors
        .iter()
        .filter_map(|inhibitor| inhibitor.application_id.as_deref())
    {
        let label = OWN_APPLICATIONS
            .iter()
            .find(|application| application.application_id == application_id)
            .map(|application| application.label.to_owned())
            .or_else(|| {
                catalog_applications()
                    .iter()
                    .find(|application| application.id == application_id)
                    .map(|application| application.title.clone())
            })
            .unwrap_or_else(|| application_id.to_owned());
        sources.insert(label);
    }
    if state
        .idle_inhibitors
        .iter()
        .any(|inhibitor| inhibitor.application_id.is_none())
    {
        sources.insert(ui_static("an application").to_owned());
    }
    if generation_state(state).recording.is_some() {
        sources.insert(ui_static("screen recording").to_owned());
    }
    sources.into_iter().collect()
}

pub(super) fn idle_inhibitor_status(state: &DesktopState) -> (String, &'static str) {
    let sources = idle_inhibitor_sources(state);
    if sources.is_empty() {
        return (
            ui_static("Keep awake: no application requests").to_owned(),
            ui_static("Automatic lock follows physical input."),
        );
    }
    let held = match sources.as_slice() {
        [one] => one.clone(),
        [one, two] => format!("{one}, {two}"),
        [one, rest @ ..] => format!("{one} + {} others", rest.len()),
        [] => unreachable!(),
    };
    (
        ui_format("Keep awake: {held}", &[("held", &held)]),
        ui_static("Automatic lock is paused; manual Lock still works."),
    )
}

pub(super) const SETTINGS_DRAW: WidgetSite = widget_site!(Draw);
