//! Builds the Point-at hierarchy from crate::layout and the painter's prepared scene so reports
//! cannot diverge from screen geometry.
//! Locations are consts beside their defining, painting, or hit-testing code rather than stamped
//! here.

use seeddesk_app_widgets::chart::{self, zoom, Part};
use seeddesk_app_widgets::field_input::Host;
use seeddesk_app_widgets::{split_pane, zoom_pan};

use crate::analysis::{Drawing, EquationSide, Outcome};
use crate::app::{App, Target};

use crate::format;
use crate::geom::Rect;
use crate::keypad;
use crate::layout::{self, Layout};
use crate::paint;
use crate::plot::{self, CurveSource, View};
use seeddesk_app_drawing::widget::{Hierarchy, WidgetInspectionPayload, WidgetRegion};

/// How far to either side of the queried column the curve is walked.
const REACH: i32 = 14;
/// How large a piece of the plot a point on a contour stands for.
const CONTOUR_PATCH: i32 = 7;

/// Describe what the window drew at one surface-local point.
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let layout = app.layout();
    if !x.is_finite() || !y.is_finite() || !layout.window.holds(x, y) {
        return None;
    }
    if app.shows_plot() && layout.stage.holds(x, y) {
        app.request_probe(x, y);
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(
        crate::locale::text("Calculator"),
        "window",
        false,
        layout.window,
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );
    if let Some(standing) = &app.standing {
        standing.inspect(&mut hierarchy, x, y);
        return hierarchy.finish(x, y);
    }

    // The divider above the keypad stands over the edges of the stage and
    // the keys either side of it.
    let divider = split_pane::Described {
        first: if app.shows_plot() {
            crate::locale::text("the plot")
        } else {
            crate::locale::text("what has been worked out")
        },
        second: crate::locale::text("the keys"),
        placed: layout::KEYPAD_SPLIT,
    };
    if layout.split.inspect(&mut hierarchy, divider, x, y) {
        return hierarchy.finish(x, y);
    }

    if layout.field.holds(x, y) {
        typing_line(app, &mut hierarchy, layout, x);
    } else if layout.answer.holds(x, y) {
        answer(app, &mut hierarchy, layout);
    } else if layout.note.holds(x, y) {
        if let Some(note) = paint::note(app) {
            hierarchy.push_rect(
                note,
                "text",
                false,
                layout.note,
                &[layout::DEFINITION, paint::NOTE_DRAW],
            );
        }
    } else if layout.stage.holds(x, y) {
        stage(app, &mut hierarchy, layout, (x, y));
    } else if let Some(index) = keypad::at(layout.keypad, x, y) {
        let label = keypad::label(index, app.angle);
        hierarchy.push_rect(
            crate::locale::message("{label} key", &[("label", label)]),
            "button",
            true,
            keypad::area_of(layout.keypad, index),
            &[
                keypad::KEY_DEFINITION,
                paint::KEYPAD_DRAW,
                keypad::KEY_HIT_TEST,
                App::KEY_ACTION,
            ],
        );
    }
    hierarchy.finish(x, y)
}

fn typing_line(app: &App, hierarchy: &mut Hierarchy, layout: Layout, x: f64) {
    let label = if app.line.is_empty() {
        crate::locale::text("the line being typed, still empty").to_owned()
    } else {
        app.line.text().to_owned()
    };
    hierarchy.push_rect(
        label,
        "text-field",
        true,
        layout.field,
        &[
            layout::DEFINITION,
            paint::TYPING_DRAW,
            crate::app::TYPING_HIT_TEST,
            crate::app::TYPING_ACTION,
        ],
    );
    let Some(view) = app.text_field().filter(|_| !app.line.is_empty()) else {
        return;
    };
    let Some(caret) = view.try_caret_at(x) else {
        return;
    };
    let index = caret.byte;
    let Some(character) = app.line.text()[index..].chars().next() else {
        return;
    };
    let Some((from, to)) = view.try_span(index, index + character.len_utf8()) else {
        return;
    };
    let area = view.area;
    let cell = Rect::new(from, area.y, (to - from).max(1), area.height).intersect(area);
    hierarchy.push_rect(
        format!("{character}"),
        "text",
        false,
        cell,
        &[paint::TYPING_DRAW, crate::app::TYPING_HIT_TEST],
    );
}

fn answer(app: &App, hierarchy: &mut Hierarchy, layout: Layout) {
    let role = match app.analysis.outcome {
        Outcome::Trouble { .. } => "error",
        Outcome::Value(_) | Outcome::Complex { .. } | Outcome::Truth(_) | Outcome::Credit => {
            "answer"
        }
        _ => "text",
    };
    let label = if app.answer_text().is_empty() {
        crate::locale::text("no answer yet").to_owned()
    } else {
        app.answer_text()
    };
    let copyable = app.answer_can_be_copied();
    let sources: &[seeddesk_app_drawing::widget::WidgetSource] = if copyable {
        &[
            layout::DEFINITION,
            paint::ANSWER_DRAW,
            App::HIT_TEST,
            App::RELEASE_ACTION,
        ]
    } else {
        &[layout::DEFINITION, paint::ANSWER_DRAW]
    };
    hierarchy.push_rect(label, role, copyable, layout.answer, sources);
}

fn stage(app: &App, hierarchy: &mut Hierarchy, layout: Layout, at: (f64, f64)) {
    let (x, y) = at;
    let Some(drawing) = app.analysis.drawing().filter(|_| app.shows_plot()) else {
        hierarchy.push_rect(
            crate::locale::text("what has been worked out"),
            "list",
            false,
            layout.stage,
            &[layout::DEFINITION, paint::HISTORY_DRAW],
        );
        if !app.history_bar().thumb.is_empty() && app.history_bar().track.holds(x, y) {
            hierarchy.push_rect(
                crate::locale::text("history scrollbar"),
                "scrollbar",
                true,
                app.history_bar().track,
                &[
                    layout::DEFINITION,
                    paint::HISTORY_DRAW,
                    App::HIT_TEST,
                    App::RELEASE_ACTION,
                ],
            );
        }
        let target = app.target_at(x, y);
        if let Some(Target::History(id) | Target::HistoryCopy(id)) = target {
            if let Some(entry) = app.history.get(id.0) {
                let row = app
                    .visible_history()
                    .find(|(shown, _)| *shown == id)
                    .expect("visible target")
                    .1;
                hierarchy.push_rect(
                    format!("{} \u{2014} {}", entry.input, entry.shown_answer()),
                    "list-item",
                    true,
                    row,
                    &[
                        layout::HISTORY_ROW_DEFINITION,
                        paint::HISTORY_DRAW,
                        App::HIT_TEST,
                        App::RELEASE_ACTION,
                    ],
                );
                if target == Some(Target::HistoryCopy(id)) {
                    hierarchy.push_rect(
                        crate::locale::text("Copy this answer"),
                        "button",
                        true,
                        layout::history_copy(row).intersect(row),
                        &[
                            layout::HISTORY_COPY_DEFINITION,
                            paint::HISTORY_DRAW,
                            App::HIT_TEST,
                            App::RELEASE_ACTION,
                        ],
                    );
                }
            }
        }
        return;
    };

    // The time slider and the button that plays it stand over whatever the
    // plot draws under them.
    if let (Some(button), Some(_)) = (
        crate::time_slider::button(app.space_plot()),
        app.analysis.time_span(),
    ) {
        if button.holds(x, y) {
            hierarchy.push_rect(
                crate::locale::text(if app.playing.is_some() {
                    "Pause the flow"
                } else {
                    "Play the flow"
                }),
                "button",
                true,
                button,
                &[
                    crate::time_slider::PLAY_DRAW,
                    App::HIT_TEST,
                    App::PRESS_HIT_TEST,
                    App::RELEASE_ACTION,
                ],
            );
            return;
        }
    }
    if let (Some(slider), Some(span)) = (app.time_slider(), app.analysis.time_span()) {
        if slider.area.holds(x, y) {
            hierarchy.push_rect(
                crate::locale::message(
                    "the time the flow is shown at, {time}",
                    &[("time", &crate::time_slider::label(span, app.along))],
                ),
                seeddesk_app_widgets::slider::ROLE,
                true,
                slider.area,
                &[
                    crate::time_slider::DRAW,
                    seeddesk_app_widgets::slider::DRAW,
                    App::PRESS_HIT_TEST,
                    crate::time_slider::ACTION,
                ],
            );
            return;
        }
    }
    if app.in_space() {
        let plot = app.space_plot();
        if plot.holds(x, y) {
            hierarchy.push_rect(
                crate::locale::text(if app.analysis.drawing() == Some(Drawing::Solid) {
                    "the shape in space, turned by dragging"
                } else {
                    "the curve through space, turned by dragging"
                }),
                "plot",
                true,
                plot,
                &[
                    layout::DEFINITION,
                    crate::space::DRAW,
                    App::PRESS_HIT_TEST,
                    App::DRAG_ACTION,
                ],
            );
        }
        return;
    }
    let view = View {
        area: layout.stage,
        analysis: &app.analysis,
        placed: app.plot_view(),
        pointer: app.pointer,
        backdrop: &app.backdrop,
        serial: app.analysis_revision,
        deadline: None,
        along: app.along,
    };
    let placed = app.plot_view();
    let (world_x, world_y) = placed.to_content((x, y));
    let seen = placed.visible();
    placed.inspect(
        hierarchy,
        crate::locale::message(
            "Plot of x from {x_start} to {x_end} and y from {y_start} to {y_end}",
            &[
                ("x_start", &(format::readout(seen.x)).to_string()),
                ("x_end", &(format::readout(seen.right())).to_string()),
                ("y_start", &(format::readout(seen.y)).to_string()),
                ("y_end", &(format::readout(seen.bottom())).to_string()),
            ],
        ),
        layout::DEFINITION,
        x,
        y,
    );
    // Shared chart owns axes and the plot frame; app-specific curve and plot contents are only
    // inspected inside Part::Plot.
    let chart = plot::chart(&app.plot_view());
    let part = chart.inspect(
        hierarchy,
        x,
        y,
        &crate::locale::message(
            "plot at {x}, {y}",
            &[
                ("x", &(format::readout(world_x)).to_string()),
                ("y", &(format::readout(world_y)).to_string()),
            ],
        ),
        true,
        // A level keeps four locations, and the chart adds where it is drawn
        // as the fourth.
        &[layout::DEFINITION, App::PRESS_HIT_TEST, App::DRAG_ACTION],
    );
    if part != Some(Part::Plot) {
        return;
    }
    // The readout stands over whatever it covers, so a point on it is on the
    // readout rather than on the curve under it.
    match plot::readout_box(&app.text, &view) {
        Some(reading) if reading.area.holds(x, y) => {
            reading.inspect(hierarchy, x, y, plot::READOUT_DEFINITION);
        }
        _ => drawn(app, hierarchy, &view, drawing, chart.plot, at),
    }
    // And the box the second button is drawing stands over everything.
    if let (Some(from), Some(to)) = (app.boxing, app.pointer) {
        let area = zoom::dragged(from, to, layout.stage);
        if area.holds(x, y) {
            hierarchy.push_rect(
                crate::locale::text("the box the view will be zoomed to"),
                "selection",
                false,
                area,
                &[App::BOX_ACTION, zoom::BOX_DRAW],
            );
        }
    }
}

fn drawn(
    _app: &App,
    hierarchy: &mut Hierarchy,
    view: &View,
    drawing: Drawing,
    inside: Rect,
    (x, y): (f64, f64),
) {
    let (world_x, world_y) = view.placed.to_content((x, y));
    let patch = Rect::new(
        x.round() as i32 - CONTOUR_PATCH / 2,
        y.round() as i32 - CONTOUR_PATCH / 2,
        CONTOUR_PATCH,
        CONTOUR_PATCH,
    )
    .intersect(inside);
    let on_plot = |boxes: Vec<Rect>| -> Vec<Rect> {
        boxes
            .into_iter()
            .map(|piece| piece.intersect(inside))
            .filter(|piece| !piece.is_empty())
            .collect()
    };

    match drawing {
        Drawing::Curve(var) => {
            let around = if var == crate::expr::Var::X {
                x.round() as i32
            } else {
                y.round() as i32
            };
            let boxes = on_plot(plot::curve_boxes(
                view,
                var,
                CurveSource::Expression,
                around,
                REACH,
            ));
            if boxes.iter().any(|box_of_curve| box_of_curve.holds(x, y)) {
                let along = if var == crate::expr::Var::X {
                    world_x
                } else {
                    world_y
                };
                hierarchy.push(
                    plot::cached_curve_value(view, CurveSource::Expression, (x, y)).map_or_else(
                        || crate::locale::text("the curve").to_owned(),
                        |value| {
                            crate::locale::message(
                                "the curve, {value} at {position}",
                                &[
                                    ("value", &(format::readout(value)).to_string()),
                                    ("position", &(format::readout(along)).to_string()),
                                ],
                            )
                        },
                    ),
                    "curve",
                    false,
                    WidgetRegion::logical_spans(boxes),
                    &[layout::DEFINITION, plot::CURVE_DRAW],
                );
            }
        }
        Drawing::Equation(var) => {
            let around = if var == crate::expr::Var::X {
                x.round() as i32
            } else {
                y.round() as i32
            };
            let along = if var == crate::expr::Var::X {
                world_x
            } else {
                world_y
            };
            for (side, name) in [
                (EquationSide::Left, crate::locale::text("the left side")),
                (EquationSide::Right, crate::locale::text("the right side")),
            ] {
                let boxes = on_plot(plot::curve_boxes(
                    view,
                    var,
                    CurveSource::Equation(side),
                    around,
                    REACH,
                ));
                if boxes.iter().any(|box_of_curve| box_of_curve.holds(x, y)) {
                    hierarchy.push(
                        plot::cached_curve_value(view, CurveSource::Equation(side), (x, y))
                            .map_or_else(
                                || name.to_owned(),
                                |value| {
                                    crate::locale::message(
                                        "{name}, {value} at {position}",
                                        &[
                                            ("name", name),
                                            ("value", &(format::readout(value)).to_string()),
                                            ("position", &(format::readout(along)).to_string()),
                                        ],
                                    )
                                },
                            ),
                        "curve",
                        false,
                        WidgetRegion::logical_spans(boxes),
                        &[layout::DEFINITION, plot::CURVE_DRAW],
                    );
                }
            }
        }
        Drawing::Field | Drawing::Contour => {
            if on_the_contour(view, x, y) {
                hierarchy.push_rect(
                    crate::locale::text("the line where both sides are equal"),
                    "curve",
                    false,
                    patch,
                    &[layout::DEFINITION, plot::CONTOUR_DRAW],
                );
            } else if drawing == Drawing::Field {
                hierarchy.push_rect(
                    plot::cached_reading(view, (x, y), "value").map_or(
                        crate::locale::text("the field here").to_owned(),
                        |value| {
                            crate::locale::message(
                                "the field, {value} here",
                                &[("value", &(value).to_string())],
                            )
                        },
                    ),
                    "field",
                    false,
                    patch,
                    &[layout::DEFINITION, plot::FIELD_DRAW],
                );
            }
        }
        Drawing::Domain => {
            hierarchy.push_rect(
                plot::cached_reading(view, (x, y), "value").map_or(
                    crate::locale::text("the colour here").to_owned(),
                    |value| {
                        crate::locale::message(
                            "the colour of {value} here",
                            &[("value", &(value).to_string())],
                        )
                    },
                ),
                "field",
                false,
                patch,
                &[layout::DEFINITION, plot::DOMAIN_DRAW],
            );
        }
        // Which member of a family the pointer is on is read off the colours.
        Drawing::Family(_) => {}
        // Where an orbit settles is read off the axes under its dots.
        Drawing::Orbit(_) | Drawing::Cloud => {}
        Drawing::Vectors => {
            hierarchy.push_rect(
                plot::cached_reading(view, (x, y), "arrow").map_or(
                    crate::locale::text("the flow here").to_owned(),
                    |value| {
                        crate::locale::message(
                            "the flow here, {value}",
                            &[("value", &(value).to_string())],
                        )
                    },
                ),
                "field",
                false,
                patch,
                &[layout::DEFINITION, plot::VECTORS_DRAW],
            );
        }
        Drawing::Escape => {
            let label = plot::cached_reading(view, (x, y), "escapes after").map_or(
                crate::locale::text("the escape picture here").to_owned(),
                |value| {
                    crate::locale::message(
                        "escapes after {value}",
                        &[("value", &(value).to_string())],
                    )
                },
            );
            hierarchy.push_rect(
                label,
                "field",
                false,
                patch,
                &[layout::DEFINITION, plot::ESCAPE_DRAW],
            );
        }
        Drawing::Phase => {
            let label = plot::cached_reading(view, (x, y), "ends at").map_or(
                crate::locale::text("the flow here").to_owned(),
                |value| {
                    crate::locale::message(
                        "the flow from here ends at {value}",
                        &[("value", &value)],
                    )
                },
            );
            hierarchy.push_rect(
                label,
                "field",
                false,
                patch,
                &[layout::DEFINITION, plot::PHASE_DRAW],
            );
        }
        // A curve through space is answered for before the plane's view is.
        Drawing::Space | Drawing::Solid => {}
        Drawing::Path => {
            let reach = f64::from(CONTOUR_PATCH) / 2.0;
            let boxes: Vec<Rect> = plot::path_strokes(view)
                .into_iter()
                .filter(|[from, to]| {
                    from.0.min(to.0) - reach <= x
                        && x <= from.0.max(to.0) + reach
                        && from.1.min(to.1) - reach <= y
                        && y <= from.1.max(to.1) + reach
                })
                .map(|[from, to]| {
                    let left = from.0.min(to.0).floor() as i32 - 1;
                    let top = from.1.min(to.1).floor() as i32 - 1;
                    let right = from.0.max(to.0).ceil() as i32 + 1;
                    let bottom = from.1.max(to.1).ceil() as i32 + 1;
                    Rect::new(left, top, right - left, bottom - top).intersect(inside)
                })
                .filter(|box_of_stroke| !box_of_stroke.is_empty())
                .collect();
            if !boxes.is_empty() {
                hierarchy.push(
                    crate::locale::text("the path"),
                    "curve",
                    false,
                    WidgetRegion::logical_spans(boxes),
                    &[layout::DEFINITION, plot::PATH_DRAW],
                );
            }
        }
    }
}

/// Matches the painter's sign-change criterion over the CONTOUR_PATCH neighborhood rather than
/// testing near-zero value.
fn on_the_contour(view: &View, x: f64, y: f64) -> bool {
    plot::cached_contour(view, x, y, f64::from(CONTOUR_PATCH) / 2.0)
}

pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::inventory_probe as probe;
    let layout = app.layout();
    let mut points = Vec::new();
    let window = layout.window;
    if let Some(standing) = &app.standing {
        probe!(&mut points, window, window);
        for area in standing.areas() {
            probe!(&mut points, window, area);
        }
        return seeddesk_app_ui::inventory::collect(
            seeddesk_app_drawing::widget::build_id(),
            max_nodes,
            points,
            |x, y| payload(app, x, y),
            &[],
            |node| node.interaction(),
        );
    }
    probe!(
        &mut points,
        window,
        window,
        layout.field,
        layout.answer,
        layout.note,
        layout.stage
    );
    for index in 0..keypad::KEYS.len() {
        probe!(&mut points, window, keypad::area_of(layout.keypad, index));
    }
    probe!(&mut points, window, layout.split.grip);
    if let Some(slider) = app.time_slider() {
        probe!(&mut points, window, slider.area);
    }
    if let (Some(button), Some(_)) = (
        crate::time_slider::button(app.space_plot()),
        app.analysis.time_span(),
    ) {
        probe!(&mut points, window, button);
    }
    if !app.shows_plot() {
        for (_, row) in app.visible_history() {
            probe!(
                &mut points,
                window,
                row,
                layout::history_copy(row).intersect(row)
            );
        }
        probe!(
            &mut points,
            window,
            app.history_bar().track,
            app.history_bar().thumb
        );
    }
    seeddesk_app_ui::inventory::collect(
        seeddesk_app_drawing::widget::build_id(),
        max_nodes,
        points,
        |x, y| payload(app, x, y),
        // The plot inside the chart is as far as the inventory goes: what is
        // drawn on it is only there to point at.
        &["text-field", chart::PLOT_ROLE],
        |node| {
            if node.role == split_pane::ROLE {
                return split_pane::interaction(app.keypad_split.has_keys());
            }
            if node.role == zoom_pan::ROLE {
                return zoom_pan::interaction();
            }
            if node.role == seeddesk_app_widgets::slider::ROLE {
                return seeddesk_app_widgets::slider::interaction(true, None).into();
            }
            let mut state = node.interaction();
            if node.role == "text-field" {
                state.focused = Some(true);
            }
            if node.role == "button"
                && node.label
                    == crate::locale::message(
                        "{label} key",
                        &[(
                            "label",
                            keypad::label(
                                keypad::KEYS
                                    .iter()
                                    .position(|key| matches!(key.action, keypad::Action::Angle))
                                    .expect("angle key"),
                                app.angle,
                            ),
                        )],
                    )
            {
                state.checked = Some(app.angle == crate::eval::Angle::Degrees);
            }
            state
        },
    )
}

#[cfg(test)]
mod tests {
    use super::payload;
    use crate::app::{App, Key};
    use crate::keypad;
    use crate::test_support::{centre, click_at, plot_view, typing};
    use crate::theme;
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{
        SceneRect, WidgetInspectionPayload as Payload, WidgetSource, WidgetSourcePurpose as P,
    };
    use seeddesk_app_widgets::chart::{self, readout, zoom};
    use seeddesk_app_widgets::zoom_pan;

    fn inv(app: &App) -> seeddesk_app_ui::inventory::Inventory {
        super::inventory(app, 128)
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        check_probes(1, p, |x, y| payload(app, x, y))
    }
    fn four(s: &[WidgetSource]) {
        let p: Vec<_> = s.iter().map(|x| x.purpose).collect();
        assert_eq!(p, [P::Definition, P::Draw, P::HitTest, P::Action]);
    }

    #[test]
    fn keypad_line_answer_history_and_wire_schema_probes() {
        let empty = typing("");
        let el = empty.layout();
        let k0 = keypad::area_of(el.keypad, 0);
        let gap = (f64::from(k0.right()) + 1.0, f64::from(k0.y + k0.height / 2));
        let ea = run(
            &empty,
            &[
                (centre(k0), "window/button!", "C key", true),
                (centre(el.answer), "window/text", "no answer yet", false),
                (gap, "window", "Calculator", false),
            ],
        );
        assert!(!ea[0].nodes[0].interactive);
        four(&ea[0].nodes[1].sources);
        assert_app_sources(&ea[0], pf!("src/"), false);
        let files: Vec<_> = ea[0].nodes[1].sources.iter().map(|s| s.path()).collect();
        let (kp, pt, ap) = (pf!("src/keypad.rs"), pf!("src/paint.rs"), pf!("src/app.rs"));
        assert_eq!(files, [kp, pt, kp, ap]);

        let calc = typing("6*7");
        let cl = calc.layout();
        let ta = seeddesk_app_widgets::controls::field_text_area(cl.field);
        let ch = (f64::from(ta.x) + 2.0, f64::from(ta.y + ta.height / 2));
        let ca = run(
            &calc,
            &[
                (centre(cl.answer), "window/answer!", "= 42", true),
                (centre(cl.field), "window/text-field!", "6*7", true),
                (ch, "window/text-field/text", "6", false),
            ],
        );
        four(&ca[0].nodes[1].sources);
        let enc = assert_wire_schema(&ca[1], 1, SceneRect::from_logical(cl.field), 256 * 1024);
        assert_eq!(enc["nodes"][1]["sources"][3]["purpose"], "action");

        let mut rec = typing("6*7");
        rec.key(Key::Enter);
        let row = centre(crate::layout::history_row(rec.layout().stage, 0));
        rec.pointer_moved(row.0, row.1);
        run(
            &rec,
            &[(row, "window/list/list-item", "6*7 \u{2014} 42", true)],
        );
    }

    #[test]
    fn plot_curves_equations_implicit_field_readout_and_zoom_box() {
        let (zr, cr, pr) = (zoom_pan::ROLE, chart::ROLE, chart::PLOT_ROLE);
        let base = format!("window/{zr}/{cr}/{pr}");
        let (curve, field) = (format!("{base}/curve"), format!("{base}/field"));

        let line = typing("x");
        let st = line.layout().stage;
        let corner = (f64::from(st.x + 4), f64::from(st.y + 4));
        let la = run(
            &line,
            &[
                (centre(st), &curve, "the curve, *", false),
                (corner, &base, "", true),
            ],
        );
        let (n1, n2) = (&la[0].nodes[1], &la[0].nodes[2]);
        assert!(n1.label.starts_with("Plot of x from ") && n1.sources.contains(&zoom_pan::ZOOM));
        assert!(n2.label.starts_with("plot at ") && n2.interactive);
        assert!(n2.sources.contains(&chart::DRAW) && la[0].nodes[4].region.spans.len() > 4);

        let eq = typing("3x = 10");
        let ev = |p| eq.plot_view().to_window(p);
        run(
            &eq,
            &[
                (ev((0.0, 0.0)), &curve, "the left side, 0 at 0*", false),
                (ev((0.0, 10.0)), &curve, "the right side, 10 at 0*", false),
            ],
        );

        let circle = typing("x^2+y^2=9");
        let cv = |p| circle.plot_view().to_window(p);
        const EQ: &str = "the line where both sides are equal";
        run(
            &circle,
            &[
                (cv((3.0, 0.0)), &curve, EQ, false),
                (cv((0.0, 0.0)), &base, "", true),
            ],
        );

        let fapp = typing("x*y");
        let fp = fapp.plot_view().to_window((2.0, 2.0));
        run(&fapp, &[(fp, &field, "the field, 4*", false)]);

        let mut q = typing("x^2");
        let qs = q.layout().stage;
        q.pointer_moved(f64::from(qs.x + 100), f64::from(qs.y + 60));
        q.request_plot(1);
        let rd = crate::plot::readout_box(&q.text, &plot_view(&q)).expect("readout");
        assert!(rd.area.x > qs.centre_x() && rd.area.y > qs.centre_y());
        let ro = run(&q, &[(centre(rd.area), "", "", false)]);
        assert_eq!(roles(&ro[0])[..5], ["window", zr, cr, pr, readout::ROLE]);
        assert!(ro[0].nodes[4].label.starts_with("x: ") && !roles(&ro[0]).contains(&"curve"));
        let rsrc = [crate::plot::READOUT_DEFINITION, readout::DRAW];
        assert_eq!(ro[0].nodes[4].sources, rsrc);

        q.pointer_moved(f64::from(qs.x + 40), f64::from(qs.y + 30));
        q.press_box();
        q.pointer_moved(f64::from(qs.x + 200), f64::from(qs.y + 120));
        let pt = (f64::from(qs.x + 100), f64::from(qs.y + 60));
        let bx = run(&q, &[(pt, "", "", false)]);
        let last = bx[0].nodes.last().unwrap();
        assert!(last.role == "selection" && last.sources == [App::BOX_ACTION, zoom::BOX_DRAW]);
        assert!(!roles(&payload(&q, f64::from(qs.x + 300), pt.1).unwrap()).contains(&"selection"));
    }

    #[test]
    fn inspection_uses_the_note_the_painter_uses_in_the_current_view() {
        for (input, prefix) in [
            ("sin(x)", "zeros in view"),
            ("exp(x) = 2", "solution in view"),
        ] {
            let app = typing(input);
            let fb = app.analysis.note();
            app.backdrop.clear();
            assert_eq!(app.note_text(), fb);
            app.requested_plot_for_test();
            crate::paint::prepare_plot(&app, 1, None);
            let note = app.backdrop.found_note(app.analysis_revision).unwrap();
            assert_eq!(app.note_text().as_deref(), Some(note.as_str()));
            let np = centre(app.layout().note);
            run(&app, &[(np, "window/text", &note, false)]);
            let _ = find(&inv(&app), "", &note);
            assert!(note.starts_with(prefix) && Some(note) != fb);
            let s = fb
                .as_deref()
                .is_some_and(|n| n.starts_with("searched from"));
            assert!(input != "exp(x) = 2" || s);
        }
        let cert = typing("x + 3 = 0");
        cert.requested_plot_for_test();
        crate::paint::prepare_plot(&cert, 1, None);
        assert!(cert.analysis.marked() == [-3.0] && cert.note_text().is_none());
        assert!(cert.backdrop.found_note(cert.analysis_revision).is_none());
        assert!(cert.analysis.note().is_none());
    }

    #[test]
    fn out_of_bounds_and_grid_sweep_never_point_at_inspect_rs() {
        let empty = typing("");
        let h = empty.layout().window.height;
        assert_oob(theme::INITIAL_WIDTH, h, |x, y| payload(&empty, x, y));
        for input in ["", "6*7", "x", "x^2+y^2=9", "x*y"] {
            let mut app = typing(input);
            app.key(Key::Enter);
            let w = app.layout().window;
            assert_grid((w.width, w.height), (7, 7), 0, false, |x, y| {
                app.pointer_moved(x, y);
                payload(&app, x, y)
            });
        }
    }

    #[test]
    fn inventory_keys_toggle_history_plot_truncation_and_press_roundtrip() {
        let mut app = typing("");
        let before = inv(&app);
        assert!(before.nodes_complete);
        assert_inventory(&before, |x, y| payload(&app, x, y));
        let btns = before.nodes.iter().filter(|n| n.role == "button").count();
        assert_eq!(btns, keypad::KEYS.len());
        let _ = find(&before, "text-field", "");
        let seven = find(&before, "button", "7 key");
        assert!(seven.interaction.enabled && seven.interaction.supports_press);
        let want = [
            keypad::KEY_DEFINITION,
            crate::paint::KEYPAD_DRAW,
            keypad::KEY_HIT_TEST,
            App::KEY_ACTION,
        ];
        let got = serde_json::to_value(&seven.sources).unwrap();
        assert_eq!(got, serde_json::to_value(want).unwrap());
        let checked = |i: &seeddesk_app_ui::inventory::Inventory, v| {
            i.nodes.iter().any(|n| n.interaction.checked == Some(v))
        };
        assert!(checked(&before, false));
        app.act(keypad::Action::Angle);
        assert!(checked(&inv(&app), true));

        let (x, y) = node_center(seven);
        click_at(&mut app, x, y);
        assert!(find(&inv(&app), "text-field", "7").interaction.focused == Some(true));

        app.record();
        app.pointer = None;
        let hist = inv(&app);
        assert!(find(&hist, "list-item", "").interaction.supports_press);
        assert_truncation(&hist, &super::inventory(&app, 2), 2);

        let plotting = typing("(x^2+y^2-1)^3-x^2*y^3=0");
        let pi = inv(&plotting);
        assert_inventory(&pi, |x, y| payload(&plotting, x, y));
        let plot = find(&pi, chart::PLOT_ROLE, "");
        assert_eq!(pi.nodes[plot.parent.expect("parent")].role, chart::ROLE);
        assert!(pi.nodes.iter().all(|n| n
            .parent
            .is_none_or(|p| pi.nodes[p].role != chart::PLOT_ROLE)));
        assert!(find_opt(&inv(&typing("12+3")), chart::PLOT_ROLE, "").is_none());
    }
}
