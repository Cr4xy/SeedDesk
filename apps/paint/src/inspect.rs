//! Widget inspection uses crate::view::Layout and hit tests directly so it cannot drift from
//! painting or input.
//! SeedDesk bounds (src/widget_inspection.rs): <=24 levels, <=4 source locations each, <=96-char
//! label.

use seeddesk_app_drawing::widget::Hierarchy;
pub use seeddesk_app_drawing::widget::{WidgetInspectionPayload, WidgetSource};
use seeddesk_app_services::regional;
use seeddesk_app_widgets::colour_picker::swatch;
use seeddesk_app_widgets::status_line::StatusLine;
use seeddesk_app_widgets::{choice, number_field, zoom_pan};

use crate::app::{self, colour_name, App, Target};
use crate::geom::Rect;
use crate::messages;
use crate::text::Text;
use crate::tool::Tool;
use crate::view::{self, Layout};

/// Where the window itself is defined, which every answer starts from. The
/// bands below it are measured by the same layout, and the picture is placed
/// by the placement, so those two name themselves.
const WINDOW_DEFINITION_SOURCE: WidgetSource = Layout::DEFINITION_SOURCE;
const OPTION_SOURCES: [WidgetSource; 4] = [
    app::SIZE_DEFINITION_SOURCE,
    view::TOOLS_DRAW_SOURCE,
    Layout::HIT_TEST_SOURCE,
    App::TOOL_ACTION_SOURCE,
];
const PALETTE_SOURCES: [WidgetSource; 4] = [
    app::PALETTE_DEFINITION_SOURCE,
    swatch::DRAW,
    Layout::HIT_TEST_SOURCE,
    App::TOOL_ACTION_SOURCE,
];
const DIALOG_SOURCES: [WidgetSource; 4] = [
    app::DIALOG_DEFINITION_SOURCE,
    view::DIALOG_DRAW_SOURCE,
    view::DialogLayout::DEFINITION_SOURCE,
    App::COMMAND_ACTION_SOURCE,
];

/// Describe the thing Paint drew at one surface-local point. `text` is the
/// font the window is drawn with, which the tooltip naming a button is as
/// wide as.
pub fn payload(app: &App, text: &Text, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    describe(app, text, view::status_line, x, y)
}

fn describe(
    app: &App,
    text: &Text,
    status_line: fn(&App, &Layout, &Text) -> StatusLine,
    x: f64,
    y: f64,
) -> Option<WidgetInspectionPayload> {
    let layout = app.layout().for_interaction();
    if !x.is_finite() || !y.is_finite() || !layout.window.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(
        messages::text(crate::TITLE),
        "window",
        false,
        layout.window,
        &[WINDOW_DEFINITION_SOURCE, view::WINDOW_DRAW_SOURCE],
    );

    // Save-changes modal inspects first, but points on the dimmed backdrop fall through to what
    // Paint drew underneath.
    // File Explorer answers its own window separately.
    if app.document.inspect(&mut hierarchy, x, y) || app.inspect_asked(&mut hierarchy, x, y) {
        return hierarchy.finish(x, y);
    }

    if app.qr_panel.inspect(app, text, &mut hierarchy, x, y) {
        return hierarchy.finish(x, y);
    }

    if let Some(tip) = view::number_adjustment_tip(app, &layout, text) {
        if tip.inspect(&mut hierarchy, x, y, app::DIALOG_DEFINITION_SOURCE) {
            return hierarchy.finish(x, y);
        }
    }
    if let Some(tip) = app.tip() {
        if view::tooltip(text, &tip, layout.window).inspect(
            &mut hierarchy,
            x,
            y,
            app::TIP_DEFINITION_SOURCE,
        ) {
            return hierarchy.finish(x, y);
        }
    }

    // The colour picker stands over the palette and the picture alike, so a
    // point on it is the picker's to answer whatever is behind it.
    if let Some((picking, places)) = app
        .picking()
        .and_then(|picking| Some((picking, layout.picker(picking.choosing)?)))
    {
        if picker_node(&mut hierarchy, picking, &places, x, y) {
            return hierarchy.finish(x, y);
        }
    }

    if let Some(dialog) = &app.dialog {
        let places = layout.dialog(dialog, &app.text);
        if places.panel().holds(x, y) {
            dialog_node(&mut hierarchy, app, dialog, x, y);
        }
        return hierarchy.finish(x, y);
    }

    // The band of commands is the shell's: it paints that toolbar and describes
    // its buttons itself.
    if layout.column.holds(x, y) {
        hierarchy.push_rect(
            messages::text("Tools"),
            "toolbar",
            false,
            layout.column,
            &[Layout::DEFINITION_SOURCE, view::TOOLS_DRAW_SOURCE],
        );
        column_node(&mut hierarchy, app, &layout, x, y);
    } else if layout.palette.holds(x, y) {
        hierarchy.push_rect(
            messages::text("Colours"),
            "toolbar",
            false,
            layout.palette,
            &[Layout::DEFINITION_SOURCE, view::PALETTE_DRAW_SOURCE],
        );
        palette_node(&mut hierarchy, app, &layout, x, y);
    } else if layout.status.holds(x, y) {
        if status_line(app, &layout, text).inspect(
            &mut hierarchy,
            x,
            y,
            &[view::STATUS_DEFINITION_SOURCE],
        ) {
            zoom_node(&mut hierarchy, app, &layout, x, y);
            export_node(&mut hierarchy, app, &layout, x, y);
        }
    } else if layout.canvas.holds(x, y) {
        let placement = app.placement();
        if placement.placed.inspect(
            &mut hierarchy,
            messages::format(
                "Picture area, shown at {percent}%",
                &[("percent", &regional::integer(placement.percent()))],
            ),
            view::Placement::DEFINITION_SOURCE,
            x,
            y,
        ) {
            picture_node(&mut hierarchy, app, layout.canvas, x, y);
        }
    }

    hierarchy.finish(x, y)
}

fn inspect_option<T: Copy + PartialEq>(
    hierarchy: &mut Hierarchy,
    items: &[(T, Rect)],
    current: T,
    (x, y): (f64, f64),
    label: impl FnOnce(T, bool) -> String,
) -> bool {
    let Some((value, area)) = items.iter().find(|(_, area)| area.holds(x, y)) else {
        return false;
    };
    hierarchy.push_rect(
        label(*value, *value == current),
        choice::ROLE,
        true,
        *area,
        &OPTION_SOURCES,
    );
    true
}

fn inspect_keyed_option<T: Copy + PartialEq>(
    hierarchy: &mut Hierarchy,
    items: &[(T, Rect)],
    current: T,
    point: (f64, f64),
    (active_key, idle_key, arg): (&'static str, &'static str, &'static str),
    value_text: impl FnOnce(T) -> String,
) -> bool {
    inspect_option(hierarchy, items, current, point, |value, active| {
        let key = if active { active_key } else { idle_key };
        messages::format(key, &[(arg, &value_text(value))])
    })
}

fn inspect_named_option<T: Copy + PartialEq>(
    hierarchy: &mut Hierarchy,
    items: &[(T, Rect)],
    current: T,
    point: (f64, f64),
    name: impl FnOnce(T) -> String,
) -> bool {
    inspect_option(hierarchy, items, current, point, |value, active| {
        let name = name(value);
        if active {
            messages::format("{name} — in use", &[("name", &name)])
        } else {
            name
        }
    })
}

fn column_node(hierarchy: &mut Hierarchy, app: &App, layout: &Layout, x: f64, y: f64) {
    if layout.column_bar.is_shown() && layout.column_bar.track.holds(x, y) {
        hierarchy.push_rect(
            messages::text("Tool settings scrollbar"),
            "scrollbar",
            true,
            layout.column_bar.track,
            &[
                Layout::DEFINITION_SOURCE,
                view::TOOLS_DRAW_SOURCE,
                Layout::HIT_TEST_SOURCE,
            ],
        );
        return;
    }
    if let Some((tool, area)) = layout.tools.iter().find(|(_, area)| area.holds(x, y)) {
        let label = if *tool == app.tool {
            messages::format("{name} — in use", &[("name", tool.label())])
        } else {
            tool.label().to_owned()
        };
        hierarchy.push_rect(
            label,
            "button",
            true,
            *area,
            &[
                Tool::DEFINITION_SOURCE,
                view::TOOLS_DRAW_SOURCE,
                Layout::HIT_TEST_SOURCE,
                App::TOOL_ACTION_SOURCE,
            ],
        );
        return;
    }
    let (settings, point) = (&app.settings, (x, y));
    if inspect_keyed_option(
        hierarchy,
        &layout.sizes,
        settings.size,
        point,
        ("{size} pixels wide — in use", "{size} pixels wide", "size"),
        regional::integer,
    ) || inspect_keyed_option(
        hierarchy,
        &layout.tolerances,
        settings.tolerance,
        point,
        (
            "Fill within {share}% — in use",
            "Fill within {share}%",
            "share",
        ),
        |tolerance| regional::integer(crate::tool::tolerance_percent(tolerance)),
    ) || inspect_named_option(hierarchy, &layout.tilts, settings.tilt, point, |tilt| {
        if tilt == 0 {
            messages::text("Shapes upright").to_owned()
        } else {
            messages::format(
                "Shapes tilted {angle}",
                &[("angle", &crate::tool::tilt_name(tilt))],
            )
        }
    }) || inspect_named_option(
        hierarchy,
        &layout.text_sizes,
        settings.text_size,
        point,
        |size| {
            messages::format(
                "Letters {size} pixels tall",
                &[("size", &regional::integer(size))],
            )
        },
    ) || inspect_named_option(
        hierarchy,
        &layout.edges,
        app.tool.edge(app.settings),
        point,
        |edge| edge.caption().to_owned(),
    ) || inspect_named_option(
        hierarchy,
        &layout.dashes,
        app.tool.dashes(app.settings),
        point,
        |dashes| dashes.caption().to_owned(),
    ) || inspect_named_option(
        hierarchy,
        &layout.callout_sizes,
        settings.callout_size,
        point,
        |size| {
            messages::format(
                "Callouts {size} pixels across",
                &[("size", &regional::integer(size))],
            )
        },
    ) || inspect_named_option(
        hierarchy,
        &layout.selecting,
        settings.selecting,
        point,
        |selecting| selecting.caption().to_owned(),
    ) || inspect_named_option(
        hierarchy,
        &layout.spray_amounts,
        settings.spray_amount,
        point,
        |amount| crate::tool::spray_caption(amount).to_owned(),
    ) || inspect_keyed_option(
        hierarchy,
        &layout.star_points,
        settings.star_points,
        point,
        (
            "{points}-pointed stars — in use",
            "{points}-pointed stars",
            "points",
        ),
        regional::integer,
    ) || inspect_keyed_option(
        hierarchy,
        &layout.opacities,
        settings.opacity,
        point,
        (
            "Opacity {opacity}% — in use",
            "Opacity {opacity}%",
            "opacity",
        ),
        regional::integer,
    ) {
        return;
    }
    if let Some((target, area)) = layout.switches().find(|(_, area)| area.holds(x, y)) {
        let label = match target {
            Target::Filled if settings.filled => messages::text("Shapes are filled").to_owned(),
            Target::Filled => messages::text("Shapes are outlined").to_owned(),
            Target::Corners => settings.corners.caption().to_owned(),
            Target::Bold => messages::text("Bold").to_owned(),
            Target::Backed => messages::text("Background").to_owned(),
            _ => messages::format(
                "The next callout is number {number} — count from 1 again",
                &[("number", &regional::integer(app.next_callout))],
            ),
        };
        hierarchy.push_rect(label, "button", true, area, &OPTION_SOURCES);
    }
}

fn palette_node(hierarchy: &mut Hierarchy, app: &App, layout: &Layout, x: f64, y: f64) {
    if layout.primary.holds(x, y) {
        hierarchy.push_rect(
            messages::format(
                "First colour {colour}",
                &[("colour", &colour_name(app.settings.colour))],
            ),
            swatch::ROLE,
            true,
            layout.primary,
            &PALETTE_SOURCES,
        );
        return;
    }
    if layout.secondary.holds(x, y) {
        hierarchy.push_rect(
            messages::format(
                "Second colour {colour}",
                &[("colour", &colour_name(app.secondary))],
            ),
            swatch::ROLE,
            true,
            layout.secondary,
            &PALETTE_SOURCES,
        );
        return;
    }
    if let Some((index, area)) = layout.swatches.iter().find(|(_, area)| area.holds(x, y)) {
        let colour = app::PALETTE[*index];
        hierarchy.push_rect(
            colour_name(colour),
            swatch::ROLE,
            true,
            *area,
            &PALETTE_SOURCES,
        );
        return;
    }
    if let Some((index, area)) = layout.recent.iter().find(|(_, area)| area.holds(x, y)) {
        match app.recent.get(*index) {
            Some(colour) => hierarchy.push_rect(
                messages::format(
                    "Recent colour {colour}",
                    &[("colour", &colour_name(*colour))],
                ),
                swatch::ROLE,
                true,
                *area,
                &PALETTE_SOURCES,
            ),
            None => hierarchy.push_rect(
                messages::text("Room for a colour you mix or pick"),
                swatch::ROLE,
                false,
                *area,
                &PALETTE_SOURCES,
            ),
        }
    }
}

fn picker_node(
    hierarchy: &mut Hierarchy,
    picking: &app::Picking,
    places: &seeddesk_app_widgets::colour_picker::panel::Placed,
    x: f64,
    y: f64,
) -> bool {
    let sources = [
        app::PICKER_DEFINITION_SOURCE,
        view::PICKER_DRAW_SOURCE,
        view::PICKER_DEFINITION_SOURCE,
        App::TOOL_ACTION_SOURCE,
    ];
    let colour = app::colour_name(seeddesk_app_widgets::colour_picker::opaque(
        picking.picker.rgb(),
    ));
    let key = match picking.choosing {
        app::Choosing::First => "Colour picker for the first colour, at {colour}",
        app::Choosing::Second => "Colour picker for the second colour, at {colour}",
    };
    seeddesk_app_widgets::colour_picker::panel::inspect(
        hierarchy,
        places,
        messages::format(key, &[("colour", &colour)]),
        x,
        y,
        &sources,
        &sources,
    )
}

fn zoom_node(hierarchy: &mut Hierarchy, app: &App, layout: &Layout, x: f64, y: f64) {
    if let Some((command, area)) = layout.zoom.iter().find(|(_, area)| area.holds(x, y)) {
        let label = if *command == crate::app::Command::ZoomActual {
            messages::format(
                "Shown at {percent}%",
                &[("percent", &regional::integer(app.placement().percent()))],
            )
        } else {
            command.hint().to_owned()
        };
        hierarchy.push_rect(
            label,
            "button",
            app.enabled(*command),
            *area,
            &[
                app::COMMAND_DEFINITION_SOURCE,
                view::STATUS_DRAW_SOURCE,
                Layout::HIT_TEST_SOURCE,
                App::COMMAND_ACTION_SOURCE,
            ],
        );
    }
}

fn export_node(hierarchy: &mut Hierarchy, app: &App, layout: &Layout, x: f64, y: f64) {
    let Some((target, area)) = view::export_buttons(app, layout)
        .into_iter()
        .find(|(_, area)| area.holds(x, y))
    else {
        return;
    };
    let Some((failure, _)) = view::shown_export_failure(app) else {
        return;
    };
    let name = view::file_name(&failure.path);
    let key = match target {
        Target::RetryExport(_) => "Try exporting {name} again",
        _ => "Dismiss the failed export of {name}",
    };
    hierarchy.push_rect(
        messages::format(key, &[("name", &name)]),
        "button",
        app.export_button_enabled(target),
        area,
        &[
            view::EXPORT_DEFINITION_SOURCE,
            view::STATUS_DRAW_SOURCE,
            Layout::HIT_TEST_SOURCE,
            App::COMMAND_ACTION_SOURCE,
        ],
    );
}

fn picture_node(hierarchy: &mut Hierarchy, app: &App, canvas: Rect, x: f64, y: f64) {
    let placement = app.placement();
    if let Some(frame) = app.words_frame().filter(|_| app.words_held_at(x, y)) {
        let frame = frame.intersect(canvas);
        if frame.holds(x, y) {
            hierarchy.push_rect(
                messages::text("Frame round the words, which drags them about"),
                "handle",
                true,
                frame,
                &[
                    app::lettering::FRAME_DEFINITION_SOURCE,
                    view::PICTURE_DRAW_SOURCE,
                    view::Placement::HIT_TEST_SOURCE,
                    App::FRAME_ACTION_SOURCE,
                ],
            );
            return;
        }
    }
    // A piece's own handles stand in front of everything else on the
    // picture, as they do for the pointer.
    if let Some(piece) = app.piece() {
        for (handle, area) in placement.piece_handles(piece) {
            if area.holds(x, y) {
                hierarchy.push_rect(
                    handle.piece_label(),
                    "handle",
                    true,
                    area,
                    &[
                        app::HANDLE_DEFINITION_SOURCE,
                        view::PICTURE_DRAW_SOURCE,
                        view::Placement::HIT_TEST_SOURCE,
                        App::SCALE_ACTION_SOURCE,
                    ],
                );
                return;
            }
        }
    }
    for (handle, area) in placement.handles() {
        if area.holds(x, y) {
            hierarchy.push_rect(
                handle.label(),
                "handle",
                true,
                area,
                &[
                    app::HANDLE_DEFINITION_SOURCE,
                    view::PICTURE_DRAW_SOURCE,
                    view::Placement::HIT_TEST_SOURCE,
                    App::HANDLE_ACTION_SOURCE,
                ],
            );
            return;
        }
    }
    let picture = placement.picture();
    let on_picture = picture.holds(x, y);
    if on_picture {
        hierarchy.push_rect(
            messages::format(
                "Picture {width} × {height}",
                &[
                    ("width", &app.image.width().to_string()),
                    ("height", &app.image.height().to_string()),
                ],
            ),
            "image",
            true,
            picture,
            &[
                app::PICTURE_DEFINITION_SOURCE,
                view::PICTURE_DRAW_SOURCE,
                view::Placement::HIT_TEST_SOURCE,
                App::DRAW_ACTION_SOURCE,
            ],
        );
    }

    let pixel = placement.pixel(x, y);
    if let Some(floating) = &app.floating {
        let bounds = placement.window_rect(floating.bounds()).intersect(canvas);
        if bounds.holds(x, y) {
            hierarchy.push_rect(
                messages::format(
                    "Pasted picture {width} × {height}, not put down yet",
                    &[
                        ("width", &floating.image.width().to_string()),
                        ("height", &floating.image.height().to_string()),
                    ],
                ),
                "selection",
                true,
                bounds,
                &[
                    app::FLOATING_DEFINITION_SOURCE,
                    view::PICTURE_DRAW_SOURCE,
                    App::DRAW_ACTION_SOURCE,
                ],
            );
            return;
        }
    }
    if !on_picture {
        return;
    }
    if let Some(selection) = app.selection {
        let bounds = placement.window_rect(selection);
        if bounds.holds(x, y) {
            hierarchy.push_rect(
                messages::format(
                    "Selected {width} × {height}",
                    &[
                        ("width", &selection.width.to_string()),
                        ("height", &selection.height.to_string()),
                    ],
                ),
                "selection",
                true,
                bounds,
                &[
                    app::SELECTION_DEFINITION_SOURCE,
                    view::PICTURE_DRAW_SOURCE,
                    App::DRAW_ACTION_SOURCE,
                ],
            );
            return;
        }
    }
    // Expose individual pixel nodes only when zoomed large enough to span >= 1 logical pixel.
    let bounds = placement.window_rect(Rect::new(pixel.0, pixel.1, 1, 1));
    if bounds.holds(x, y) {
        hierarchy.push_rect(
            messages::format(
                "Pixel {x}, {y} — {colour}",
                &[
                    ("x", &pixel.0.to_string()),
                    ("y", &pixel.1.to_string()),
                    ("colour", &colour_name(app.image.pixel(pixel.0, pixel.1))),
                ],
            ),
            "pixel",
            true,
            bounds,
            &[
                app::PICTURE_DEFINITION_SOURCE,
                view::PICTURE_DRAW_SOURCE,
                view::Placement::HIT_TEST_SOURCE,
                App::DRAW_ACTION_SOURCE,
            ],
        );
    }
}

fn dialog_node(hierarchy: &mut Hierarchy, app: &App, dialog: &crate::app::Dialog, x: f64, y: f64) {
    let places = app.layout().dialog(dialog, &app.text);
    let answers = view::dialog_answers(dialog);
    if seeddesk_app_widgets::dialog::inspect(
        hierarchy,
        &places.frame,
        &view::dialog_spec(dialog, &answers),
        x,
        y,
        &[app::DIALOG_DEFINITION_SOURCE, view::DIALOG_DRAW_SOURCE],
        &DIALOG_SOURCES,
    ) {
        return;
    }
    match places.target_at(x, y) {
        Some(Target::Field(index)) => {
            let (_, _, entry) = places.fields[index];
            let name = dialog.panel.field(index);
            let Some(number) = dialog.fields.get(index) else {
                return;
            };
            hierarchy.push_rect(
                format!("{name}: {}", number.text()),
                number_field::ROLE,
                true,
                entry,
                &DIALOG_SOURCES,
            );
            let size = view::size_layout(entry, number, &app.text);
            let arrow = match size.hit(x, y) {
                Some(number_field::Part::Up) => Some((number_field::UP_LABEL, size.up)),
                Some(number_field::Part::Down) => Some((number_field::DOWN_LABEL, size.down)),
                _ => None,
            };
            if let Some((label, area)) = arrow {
                hierarchy.push_rect(
                    label,
                    number_field::ARROW_ROLE,
                    true,
                    area,
                    &[
                        app::DIALOG_DEFINITION_SOURCE,
                        number_field::DRAW,
                        view::DialogLayout::DEFINITION_SOURCE,
                        App::COMMAND_ACTION_SOURCE,
                    ],
                );
            }
        }
        Some(target @ (Target::Scale(_) | Target::Quality(_))) => {
            let area = places
                .presets
                .iter()
                .find(|(preset, _)| *preset == target)
                .map_or(places.panel(), |(_, area)| *area);
            hierarchy.push_rect(
                view::preset_label(target),
                "button",
                true,
                area,
                &DIALOG_SOURCES,
            );
        }
        Some(Target::Matte(matte)) => {
            let area = places
                .mattes
                .iter()
                .find(|(one, _)| *one == matte)
                .map_or(places.panel(), |(_, area)| *area);
            hierarchy.push_rect(
                format!("{}: {}", messages::text("Background"), matte.label()),
                choice::ROLE,
                true,
                area,
                &DIALOG_SOURCES,
            );
        }
        Some(Target::Keep) => hierarchy.push_rect(
            messages::text(if dialog.keep {
                "Keep the proportions — on"
            } else {
                "Keep the proportions — off"
            }),
            "checkbox",
            true,
            places.keep,
            &DIALOG_SOURCES,
        ),
        _ => {
            if let Some(export) = dialog.export.as_ref().filter(|_| places.size.holds(x, y)) {
                let words = export.size_words();
                hierarchy.push_rect(words, "text", false, places.size, &DIALOG_SOURCES[..3]);
            }
        }
    }
}

pub fn inventory(app: &App, text: &Text, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::{inventory_is_rect as is_rect, inventory_probe as probe};
    let layout = app.layout().for_interaction();
    let dialog_placed = app
        .dialog
        .as_ref()
        .map(|dialog| layout.dialog(dialog, &app.text));
    let mut points = Vec::new();
    let window = layout.window;
    probe!(&mut points, window, window);
    let mut question = app.document.question_areas();
    question.extend(app.asked_areas());
    if let Some(tip) = view::number_adjustment_tip(app, &layout, text) {
        probe!(&mut points, window, tip.area);
    }
    if let Some(tip) = app.tip() {
        probe!(&mut points, window, view::tooltip(text, &tip, window).area);
    }
    if let Some(places) = app
        .picking()
        .and_then(|picking| layout.picker(picking.choosing))
    {
        for area in places.areas() {
            probe!(&mut points, window, area);
        }
    }
    if !question.is_empty() {
        for area in question {
            probe!(&mut points, window, area);
        }
    } else if let Some(placed) = app.qr_panel_layout(text) {
        for area in placed.frame.areas() {
            probe!(&mut points, window, area);
        }
    } else if let (Some(dialog), Some(placed)) = (&app.dialog, &dialog_placed) {
        for area in placed.frame.areas() {
            probe!(&mut points, window, area);
        }
        probe!(&mut points, window, placed.keep, placed.size);
        for (index, label, field) in &placed.fields {
            probe!(&mut points, window, *label, *field);
            if let Some(number) = dialog.fields.get(*index) {
                let size = view::size_layout(*field, number, &app.text);
                probe!(&mut points, window, size.up, size.down);
            }
        }
        for (_, area) in &placed.presets {
            probe!(&mut points, window, *area);
        }
        for (_, area) in &placed.mattes {
            probe!(&mut points, window, *area);
        }
    } else {
        probe!(
            &mut points,
            window,
            layout.column,
            layout.canvas,
            layout.palette,
            layout.primary,
            layout.secondary
        );
        for (_, area) in layout.switches() {
            probe!(&mut points, window, area);
        }
        for area in view::described_status_line(app, &layout, text).areas() {
            probe!(&mut points, window, area);
        }
        for (_, area) in &layout.zoom {
            probe!(&mut points, window, *area);
        }
        for (_, area) in view::export_buttons(app, &layout) {
            probe!(&mut points, window, area);
        }
        macro_rules! probe_groups {
            ($($group:ident),*) => {
                $(for (_, area) in &layout.$group {
                    probe!(&mut points, window, *area);
                })*
            };
        }
        probe_groups!(
            tools,
            sizes,
            selecting,
            tolerances,
            opacities,
            star_points,
            spray_amounts,
            tilts,
            dashes,
            text_sizes,
            callout_sizes,
            edges,
            swatches,
            recent
        );
        let placement = app.placement();
        probe!(
            &mut points,
            window,
            placement.picture().intersect(layout.canvas)
        );
        for (_, area) in placement.handles() {
            probe!(&mut points, window, area.intersect(layout.canvas));
        }
        if let Some(piece) = app.piece() {
            for (_, area) in placement.piece_handles(piece) {
                probe!(&mut points, window, area.intersect(layout.canvas));
            }
        }
        for selection in app
            .selection
            .into_iter()
            .chain(app.floating.as_ref().map(|floating| floating.bounds()))
        {
            probe!(
                &mut points,
                window,
                placement.window_rect(selection).intersect(layout.canvas)
            );
        }
    }
    seeddesk_app_ui::inventory::collect(
        crate::build_id(),
        max_nodes,
        points,
        |x, y| {
            let mut answer = describe(app, text, view::described_status_line, x, y)?;
            // Picture pixels remain point-only; selections and resize handles
            // are controls with their own drawing and pointer actions.
            answer.nodes.retain(|node| node.role != "pixel");
            Some(answer)
        },
        &[],
        |node| {
            if node.role == zoom_pan::ROLE {
                return zoom_pan::interaction();
            }
            let mut state = node.interaction();
            for (command, area) in &layout.zoom {
                if is_rect!(node, *area) && node.role == "button" {
                    state.enabled(app.enabled(*command));
                }
            }
            for (tool, area) in &layout.tools {
                if is_rect!(node, *area) && state.interactive {
                    state.selected = Some(*tool == app.tool);
                }
            }
            if node.role == choice::ROLE {
                if let Some((_, chosen)) = option_answers(app, &layout)
                    .into_iter()
                    .find(|(area, _)| is_rect!(node, *area))
                {
                    state = seeddesk_app_ui::inventory::Interaction::from(choice::interaction(
                        chosen,
                        node.interactive,
                        None,
                    ));
                }
            }
            for (index, area) in &layout.swatches {
                if is_rect!(node, *area) && state.interactive {
                    state.selected = Some(app::PALETTE[*index] == app.settings.colour);
                }
            }
            for (target, area) in layout.switches() {
                if is_rect!(node, area) && state.interactive {
                    state.checked = match target {
                        Target::Filled => Some(app.settings.filled),
                        Target::Bold => Some(app.settings.bold),
                        Target::Backed => Some(app.settings.backed),
                        _ => None,
                    };
                }
            }
            if let (Some(dialog), Some(placed)) = (&app.dialog, &dialog_placed) {
                let focused = dialog.focused();
                let answers = placed
                    .frame
                    .buttons
                    .iter()
                    .copied()
                    .zip([Target::Cancel, Target::Confirm]);
                let presets = placed.presets.iter().map(|(target, area)| (*area, *target));
                let mattes = placed
                    .mattes
                    .iter()
                    .map(|(matte, area)| (*area, Target::Matte(*matte)));
                for (area, target) in answers
                    .chain(presets)
                    .chain(mattes)
                    .chain([(placed.keep, Target::Keep)])
                {
                    if is_rect!(node, area) && state.interactive {
                        state.checked = match (target, &dialog.export) {
                            (Target::Keep, _) => Some(dialog.keep),
                            (Target::Quality(quality), _) => {
                                Some(dialog.quality() == Some(quality))
                            }
                            (Target::Matte(matte), Some(export)) => Some(export.matte == matte),
                            _ => state.checked,
                        };
                    }
                    if is_rect!(node, area) && state.interactive {
                        state.focused = Some(focused == Some(target));
                    }
                }
                for (index, _, area) in &placed.fields {
                    let Some(number) = dialog.fields.get(*index) else {
                        continue;
                    };
                    if is_rect!(node, *area) && node.role == number_field::ROLE {
                        state = seeddesk_app_ui::inventory::Interaction::from(
                            number_field::interaction(
                                node.interactive,
                                Some(*index == dialog.focus),
                            ),
                        );
                    }
                    let size = view::size_layout(*area, number, &app.text);
                    for (part, arrow) in [
                        (number_field::Part::Up, size.up),
                        (number_field::Part::Down, size.down),
                    ] {
                        if is_rect!(node, arrow) && node.role == number_field::ARROW_ROLE {
                            state = seeddesk_app_ui::inventory::Interaction::from(
                                number_field::arrow_interaction(number, part, true),
                            );
                        }
                    }
                }
            }
            state
        },
    )
}

fn push_answers<T: PartialEq>(answers: &mut Vec<(Rect, bool)>, items: &[(T, Rect)], current: T) {
    answers.extend(items.iter().map(|(value, area)| (*area, *value == current)));
}

fn option_answers(app: &App, layout: &Layout) -> Vec<(Rect, bool)> {
    let settings = &app.settings;
    let mut answers = Vec::new();
    push_answers(&mut answers, &layout.sizes, settings.size);
    push_answers(&mut answers, &layout.opacities, settings.opacity);
    push_answers(&mut answers, &layout.selecting, settings.selecting);
    push_answers(&mut answers, &layout.tolerances, settings.tolerance);
    push_answers(&mut answers, &layout.star_points, settings.star_points);
    push_answers(&mut answers, &layout.spray_amounts, settings.spray_amount);
    push_answers(&mut answers, &layout.tilts, settings.tilt);
    push_answers(&mut answers, &layout.dashes, app.tool.dashes(*settings));
    push_answers(&mut answers, &layout.callout_sizes, settings.callout_size);
    push_answers(&mut answers, &layout.text_sizes, settings.text_size);
    push_answers(&mut answers, &layout.edges, app.tool.edge(app.settings));
    answers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Command;
    use crate::image::Image;
    use crate::test_support::{plain_floating, started_app as app};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::widget::{SceneRect, SCENE_UNITS_PER_PIXEL};

    thread_local! {
        static TEXT: &'static Text = Box::leak(Box::new(Text::new().expect("a font")));
    }

    fn text() -> &'static Text {
        TEXT.with(|t| *t)
    }
    fn corner(a: Rect) -> (f64, f64) {
        (f64::from(a.x) + 2.0, f64::from(a.y) + 2.0)
    }
    fn item<T: PartialEq>(s: &[(T, Rect)], want: T) -> Rect {
        s.iter().find(|(k, _)| *k == want).unwrap().1
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<WidgetInspectionPayload> {
        check_probes(1, p, |x, y| payload(app, text(), x, y))
    }
    fn inv(app: &App) -> seeddesk_app_ui::inventory::Inventory {
        let i = super::inventory(app, text(), 128);
        assert_inventory(&i, |x, y| payload(app, text(), x, y));
        i
    }

    #[test]
    fn picture_commands_tools_choices_status_and_wire_schema_probes() {
        let mut app = app();
        app.image.set(10, 20, 0xff2e_3440);
        app.image.set(3, 4, 0xff10_2030);
        app.choose_tool(Tool::Line);
        app.report_trouble("That picture could not be opened.");
        let l = app.layout().for_interaction();
        let line = view::status_line(&app, &l, text());
        let ml = |a: Rect| (f64::from(a.x) + 2.0, f64::from(a.y + a.height / 2));
        let wp = |x, y| app.placement().window_point(x, y);
        let (sz, sz_a) = l.sizes[0];
        let (da, da_a) = l.dashes[1];
        let (si, sw_a) = l.swatches[3];
        let (z0, z0_a) = l.zoom[0];
        let ltool = item(&l.tools, Tool::Line);
        let sz_p = format!("{sz} pixels wide*");
        let da_p = format!("{}*", da.caption());
        let sw_l = colour_name(app::PALETTE[si]);
        let dim = format!("{} × {}", app.image.width(), app.image.height());
        let px_r = format!("window/{}/image/pixel", zoom_pan::ROLE);
        let ch_r = format!("window/toolbar/{}", choice::ROLE);
        const TB: &str = "window/toolbar/button";
        const SB: &str = "window/status-bar/text";
        const TROUBLE: &str = "That picture could not be opened.";

        let a = run(
            &app,
            &[
                (wp(10.5, 20.5), &px_r, "Pixel 10, 20 — #2e3440", true),
                (wp(3.5, 4.5), &px_r, "Pixel 3, 4 — #102030", true),
                (corner(ltool), TB, "Line — in use", true),
                (corner(sz_a), &ch_r, &sz_p, true),
                (da_a.middle(), &ch_r, &da_p, true),
                (corner(sw_a), "window/toolbar/swatch", &sw_l, true),
                (ml(line.lead[0]), SB, &dim, false),
                (ml(line.message), SB, TROUBLE, false),
                (ml(z0_a), "window/status-bar/button", z0.hint(), true),
            ],
        );
        let pic = &a[0];
        assert_nested(pic);
        let want3 = [
            crate::TITLE,
            "Picture area, shown at 100%",
            "Picture 800 × 600",
        ];
        assert_eq!(labels(pic)[..3], want3);
        assert!(!pic.nodes[0].interactive && pic.nodes[1].interactive && pic.nodes[2].interactive);
        assert_app_sources(pic, seeddesk_app_drawing::package_file!("src/"), true);
        let files: std::collections::BTreeSet<_> =
            pic.nodes[3].sources.iter().map(|s| s.file).collect();
        assert!(files.len() >= 2, "pixel sources {files:?}");

        let pr = SceneRect::from_logical(app.placement().picture());
        let enc = assert_wire_schema(&a[1], 2, pr, 256 * 1024);
        assert_eq!(enc["nodes"][3]["sources"][2]["purpose"], "hit_test");
        assert_eq!(enc["nodes"][3]["sources"][3]["purpose"], "action");
        let got = [2, 5, 7].map(|i| a[i].nodes[1].label.as_str());
        assert_eq!(got, ["Tools", "Colours", "Status bar"]);
        let st_src = &a[7].nodes[2].sources;
        assert!(st_src.contains(&view::STATUS_DEFINITION_SOURCE));
        assert!(st_src.contains(&seeddesk_app_widgets::status_line::DRAW));
        assert!(a[8].nodes[2].sources.contains(&App::COMMAND_ACTION_SOURCE));

        let i = inv(&app);
        let choices: Vec<_> = i.nodes.iter().filter(|n| n.role == choice::ROLE).collect();
        assert!(choices.len() >= l.sizes.len() + l.dashes.len());
        for n in choices {
            let it = n.interaction;
            assert!(it.checked == Some(n.label.ends_with("— in use")) && it.selected.is_none());
            assert!(it.supports_press);
        }
    }

    #[test]
    fn selection_floating_zoom_pixel_scale_and_tooltip_probes() {
        let zr = zoom_pan::ROLE;
        let sel_r = format!("window/{zr}/image/selection");
        let out_r = format!("window/{zr}/selection");
        let img_r = format!("window/{zr}/image");
        let px_r = format!("window/{zr}/image/pixel");
        let mut app = app();
        app.selection = Some(Rect::new(100, 100, 200, 150));
        let p = app.placement().window_point(150.0, 150.0);
        run(&app, &[(p, &sel_r, "Selected 200 × 150", true)]);
        let i = inv(&app);
        assert!(find_opt(&i, "selection", "").is_some() && find_opt(&i, "pixel", "").is_none());

        app.selection = None;
        let img = Image::new(60, 40, 0xff00_00ff).unwrap();
        app.floating = Some(plain_floating(img, 20, 30));
        const PIN: &str = "Pasted picture 60 × 40, not put down yet";
        let p = app.placement().window_point(40.0, 40.0);
        run(&app, &[(p, &sel_r, PIN, true)]);

        let img = Image::new(40, 30, 0xff00_00ff).unwrap();
        let fl = plain_floating(img, app.image.width() + 20, 10);
        let fb = fl.bounds();
        app.floating = Some(fl);
        let b = app.placement().window_rect(fb);
        assert!(b.intersect(app.layout().canvas) == b);
        assert!(b.intersect(app.placement().picture()).is_empty());
        const POUT: &str = "Pasted picture 40 × 30, not put down yet";
        run(&app, &[(b.middle(), &out_r, POUT, true)]);
        let _ = find(&inv(&app), "selection", POUT);

        let mut big = self::app();
        big.image = Image::new(4000, 3000, crate::image::WHITE).unwrap();
        assert!(big.placement().zoom() < 0.5);
        let p = big.placement().window_point(2000.0, 1500.0);
        run(&big, &[(p, &img_r, "", true)]);
        big.show_at(8.0);
        run(&big, &[(big.layout().canvas.middle(), &px_r, "", true)]);

        let mut z = self::app();
        z.show_at(2.0);
        let area = z.layout().canvas;
        let act = corner(item(&z.layout().zoom, Command::ZoomActual));
        let far = (f64::from(area.right() - 1), f64::from(area.bottom() - 1));
        const ZB: &str = "window/status-bar/button";
        let za = run(&z, &[(far, "", "", true), (act, ZB, "Shown at 200%", true)]);
        let zp = &za[0].nodes[1];
        assert!(zp.role == zr && zp.label == "Picture area, shown at 200%");
        let r = zp.region.spans[0].rectangle;
        assert_eq!(r.x, area.x * SCENE_UNITS_PER_PIXEL);
        assert_eq!(r.width, area.width * SCENE_UNITS_PER_PIXEL);
        let zin = find(&inv(&z), zr, "Picture area, shown at 200%").interaction;
        assert_eq!(zin, zoom_pan::interaction());

        let mut hov = self::app();
        let (bx, by) = corner(item(&hov.layout().tools, Tool::Brush));
        hov.pointer_moved(bx, by);
        hov.tick(0);
        hov.tick(10_000);
        let tip = hov.tip().unwrap();
        let ta = view::tooltip(text(), &tip, hov.layout().window).area;
        let tp = (f64::from(ta.x + 3), f64::from(ta.y + 3));
        run(&hov, &[(tp, "window/tooltip", &tip.name, false)]);
        let _ = find(&inv(&hov), "tooltip", "");
    }

    #[test]
    fn resize_dialog_modal_masking_and_inventory() {
        let mut app = app();
        app.run(Command::Resize);
        let dlg = app.dialog.clone().unwrap();
        let pl = app.layout().dialog(&dlg, &app.text);
        let entry = pl.fields[0].2;
        let sz = view::size_layout(entry, &dlg.fields[0], &app.text);
        let nf = format!("window/dialog/{}", number_field::ROLE);
        let ar = format!("{nf}/{}", number_field::ARROW_ROLE);
        let ep = (f64::from(entry.x + 4), f64::from(entry.y + 4));
        let cp = (f64::from(pl.confirm().x + 4), f64::from(pl.confirm().y + 4));
        let a = run(
            &app,
            &[
                (ep, &nf, "Width: 800*", true),
                (sz.up.middle(), &ar, number_field::UP_LABEL, true),
                (cp, "window/dialog/button", "Resize", true),
                (corner(app.layout().tools[0].1), "window", "", false),
            ],
        );
        assert_eq!(a[0].nodes[1].label, "Resize the picture");
        assert!(a[1].nodes[2].label.starts_with("Width: 800"));
        let i = inv(&app);
        let wf = find(&i, number_field::ROLE, "Width*").interaction.focused;
        assert!(
            wf == Some(true)
                && find(&i, "", number_field::DOWN_LABEL)
                    .interaction
                    .supports_press
        );
    }

    #[test]
    fn inventory_controls_and_tool_dialog_press_roundtrip() {
        let mut app = app();
        let i = inv(&app);
        for r in ["button", "image", "handle"] {
            let _ = find(&i, r, "");
        }
        let press = |app: &mut App, label: &str| {
            let cur = super::inventory(app, text(), 128);
            let n = find(&cur, "", label);
            assert!(n.interaction.enabled && n.interaction.supports_press);
            let (x, y) = node_center(n);
            app.pointer_pressed(x, y, false);
            app.pointer_released(x, y, 1);
        };
        assert_eq!(find(&i, "", "Eraser").interaction.selected, Some(false));
        press(&mut app, "Eraser");
        let after = super::inventory(&app, text(), 128);
        assert!(find(&after, "", "Eraser — in use").interaction.selected == Some(true));
        app.run(Command::Resize);
        let dlg = super::inventory(&app, text(), 128);
        let _ = find(&dlg, "dialog", "Resize the picture");
        press(&mut app, "Cancel");
        let closed = super::inventory(&app, text(), 128);
        assert!(find_opt(&closed, "dialog", "").is_none());
        // The shell describes the command toolbar, so nothing here repeats it.
        assert!(find_opt(&closed, "", "Resize…").is_none());
        for (_, area) in &app.layout().commands {
            let (x, y) = area.middle();
            assert_eq!(
                labels(&payload(&app, text(), x, y).unwrap()),
                [crate::TITLE]
            );
        }
    }

    #[test]
    fn out_of_bounds_and_full_window_grid_contract() {
        let mut app = app();
        assert_oob(app.width, app.height, |x, y| payload(&app, text(), x, y));
        app.selection = Some(Rect::new(0, 0, 100, 100));
        assert_grid((1100, 760), (23, 19), 0, true, |x, y| {
            payload(&app, text(), x, y)
        });
    }
}
