//! Builds **Point at...** inspection answers from `crate::layout` so regions match painting and
//! input.
//! Never stamp source locations here; reference `const` locations co-located with the real drawing
//! or action code.

use crate::app::{self, App, Tab};
use crate::geom::Rect;
use crate::layout::{self, Face, Laps, Layout, Tabs, Tail};
use crate::paint;
use crate::theme;
use seeddesk_app_drawing::widget::{build_id, Hierarchy, WidgetInspectionPayload};
use seeddesk_app_drawing::widget::{SceneRect, WidgetRegion, WidgetSpan};
use seeddesk_app_ui::inventory::{Interaction, Inventory, PointNode};
use seeddesk_app_widgets::split_pane;
use seeddesk_app_widgets::table::{self, Part};
use seeddesk_app_widgets::tabs::Described;

/// Number of horizontal bands approximating the ring (2 spans each around the center hole):
/// enough to read as a ring rather than a square while keeping the inspection payload within one
/// message.
const RING_BANDS: i32 = 6;

#[must_use]
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let mut layout = layout::compute(app);
    for face in &mut layout.faces {
        face.cell = face.cell.intersect(layout.face_view);
        face.card = face.card.intersect(layout.face_view);
        face.remove = face.remove.intersect(layout.face_view);
        face.dial = face.dial.intersect(layout.face_view);
        face.title = face.title.intersect(layout.face_view);
        face.clock = face.clock.intersect(layout.face_view);
        face.note = face.note.intersect(layout.face_view);
        face.detail = face.detail.intersect(layout.face_view);
    }
    if !layout.window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        crate::locale::text("Stopwatch window"),
        "window",
        false,
        layout.window,
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );
    if let Some(question) = app.close_question() {
        question.inspect(&mut nodes, x, y);
        return nodes.finish(x, y);
    }
    // The clock the length is picked in stands over everything else.
    if let Some(picker) = app.picker_layout() {
        if app.picker.inspect(&mut nodes, &picker, x, y) {
            return nodes.finish(x, y);
        }
    }

    // The divider above the laps answers for its whole grip, over the edges
    // of the panes either side of it.
    let divider = split_pane::Described {
        first: crate::locale::text("the stopwatch"),
        second: crate::locale::text("its laps"),
        placed: layout::LAPS_SPLIT,
    };
    if layout
        .split
        .is_some_and(|split| split.inspect(&mut nodes, divider, x, y))
    {
        return nodes.finish(x, y);
    }
    if layout.grid_bar.is_shown() && layout.grid_bar.track.holds(x, y) {
        nodes.push_rect(
            crate::locale::text("Countdown scrollbar"),
            "scrollbar",
            true,
            layout.grid_bar.track,
            &[layout::DEFINITION, app::SCROLL_ACTION],
        );
        return nodes.finish(x, y);
    }
    if layout.tabs.strip.holds(x, y) {
        tabs(app, &layout.tabs, &mut nodes, x, y);
    } else if let Some(face) = layout.face_at(x, y) {
        self::face(app, face, &mut nodes, x, y);
    } else if let Some(control) = layout
        .controls
        .iter()
        .find(|control| control.area.holds(x, y))
    {
        nodes.push_rect(
            crate::locale::text(control.control.label),
            "button",
            control.control.enabled,
            control.area,
            &[
                paint::CONTROL_DRAW,
                app::HIT_TEST,
                app::CONTROL_ACTION,
                layout::DEFINITION,
            ],
        );
    } else if !layout.retry.is_empty() && layout.retry.holds(x, y) {
        nodes.push_rect(
            crate::locale::text("Retry"),
            "button",
            app.retry_pointer_enabled(),
            layout.retry,
            &[
                paint::CONTROL_DRAW,
                app::HIT_TEST,
                app::CONTROL_ACTION,
                layout::DEFINITION,
            ],
        );
    } else if layout.status.holds(x, y) {
        paint::status_bar(app, layout.status, layout.retry_reserve).inspect(
            &mut nodes,
            x,
            y,
            &[layout::DEFINITION, app::STATUS_DEFINITION],
        );
    } else {
        tail(app, &layout, &mut nodes, x, y);
    }
    nodes.finish(x, y)
}

/// Enumerates provable UI nodes by probing centers of layout boxes through [`payload`],
/// ensuring inventory cannot invent roles, labels, regions, or source locations absent from point
/// inspection.
#[must_use]
pub fn inventory(app: &App, max_nodes: u32) -> Inventory {
    use seeddesk_app_ui::inventory_probe as probe;
    let mut layout = layout::compute(app);
    for face in &mut layout.faces {
        face.cell = face.cell.intersect(layout.face_view);
        face.card = face.card.intersect(layout.face_view);
        face.remove = face.remove.intersect(layout.face_view);
        face.dial = face.dial.intersect(layout.face_view);
        face.title = face.title.intersect(layout.face_view);
        face.clock = face.clock.intersect(layout.face_view);
        face.note = face.note.intersect(layout.face_view);
        face.detail = face.detail.intersect(layout.face_view);
    }
    let window = layout.window;
    let mut points = Vec::new();
    if let Some(question) = app.close_question() {
        let mut question = question.clone();
        let placed = question.lay_out(window, &app.text);
        probe!(&mut points, window, placed.panel, placed.message);
        for button in &placed.buttons {
            probe!(&mut points, window, *button);
        }
        return seeddesk_app_ui::inventory::collect(
            build_id(),
            max_nodes,
            points,
            |x, y| payload(app, x, y),
            &[],
            |node| node.interaction(),
        );
    }
    probe!(&mut points, window, window, layout.tabs.chime);
    for area in layout.tabs.strip.probes() {
        probe!(&mut points, window, area);
    }
    if layout.grid_bar.is_shown() {
        probe!(&mut points, window, layout.grid_bar.track);
    }
    for face in &layout.faces {
        probe!(
            &mut points,
            window,
            face.cell,
            face.title,
            face.clock,
            face.note,
            face.detail,
            // A point on the ring itself, which the middle of its square is
            // not.
            Rect::new(face.ring.x + face.ring.width / 2, face.ring.y + 2, 1, 1),
            face.remove
        );
    }
    for control in &layout.controls {
        probe!(&mut points, window, control.area);
    }
    probe!(&mut points, window, layout.retry);
    for area in paint::status_bar(app, layout.status, layout.retry_reserve).areas() {
        probe!(&mut points, window, area);
    }
    if let Some(split) = layout.split {
        probe!(&mut points, window, split.grip);
    }
    match &layout.tail {
        Tail::Laps(laps) => {
            if app.session.stopwatch.laps.is_empty() {
                probe!(&mut points, window, laps.empty);
            } else {
                for area in laps.table.probes() {
                    probe!(&mut points, window, area);
                }
                // Every cell of every row in sight, which the middle of its
                // row is only one of.
                let columns = layout::lap_columns();
                for index in laps.table.drawn() {
                    let row = laps.table.row(index).intersect(laps.table.body);
                    for column in 0..columns.len() {
                        probe!(&mut points, window, laps.table.cell(column, row));
                    }
                }
            }
        }
        Tail::Setter(setter) => {
            setter
                .tree
                .probes(&mut points, window, &crate::setter::Face::at_rest(app));
        }
    }
    if let Some(picker) = app.picker_layout() {
        points.extend(app.picker.probes(&picker));
    }
    let mut inventory = seeddesk_app_ui::inventory::collect(
        build_id(),
        max_nodes,
        points,
        |x, y| payload(app, x, y),
        &[],
        |node| inventory_interaction(app, &layout, node),
    );
    if let Some(setter) = layout.setter() {
        setter
            .tree
            .identify(&mut inventory, &crate::setter::Face::at_rest(app));
    }
    inventory
}

/// What only this window knows about one node: which line has the keys, which
/// tab and which face are the chosen ones, and whether the chime is on. The
/// rest — whether it can be pressed at all — is the point provider's own.
fn inventory_interaction(app: &App, layout: &Layout, node: &PointNode) -> Interaction {
    if node.role == split_pane::ROLE {
        return split_pane::interaction(app.laps_split.has_keys());
    }
    // The countdown's settings answer for their own nodes: which line has
    // the keys is told by where the line is, not by what it says.
    if let Some(state) = layout.setter().and_then(|setter| {
        setter
            .tree
            .interaction(node, &crate::setter::Face::at_rest(app))
    }) {
        return state;
    }
    let mut state = node.interaction();
    match node.role.as_str() {
        "tab" => state.selected = layout.tabs.strip.selected(node),
        // One face among several is told apart by where it is rather than by
        // what it says, which can be the same thing.
        "tile" => {
            state.selected = Some(
                layout
                    .faces
                    .iter()
                    .find(|face| face.index == app.picked)
                    .is_some_and(|face| seeddesk_app_ui::inventory_is_rect!(node, face.cell)),
            );
        }
        "checkbox" if seeddesk_app_ui::inventory_is_rect!(node, layout.tabs.chime) => {
            state.checked = Some(!app.session.muted);
        }
        _ => {}
    }
    state
}

fn tabs(app: &App, tabs: &Tabs, nodes: &mut Hierarchy, x: f64, y: f64) {
    let words = Described {
        list: crate::locale::text("Stopwatch and Countdown"),
        new_tab: "",
        empty: None,
        placed: layout::DEFINITION,
        select: app::TAB_ACTION,
        close: None,
        open: None,
    };
    tabs.strip
        .inspect(nodes, &app.tab_strip(None), &words, x, y);
    if tabs.chime.holds(x, y) {
        nodes.push_rect(
            app.chime_label(),
            "checkbox",
            app.clock_controls_ready(),
            tabs.chime,
            &[paint::TABS_DRAW, app::HIT_TEST, app::CHIME_ACTION],
        );
    }
}

fn face(app: &App, face: &Face, nodes: &mut Hierarchy, x: f64, y: f64) {
    match app.tab {
        Tab::Stopwatch => nodes.push_rect(
            crate::locale::text("The stopwatch's face"),
            "group",
            false,
            face.cell,
            &[layout::DEFINITION],
        ),
        // A countdown's face is something to press: pressing it makes that
        // countdown the one the buttons act on, and dragging it onto another
        // face swaps the two countdowns' places.
        Tab::Countdown => nodes.push_rect(
            format!(
                "{} · {}",
                app.title_of(face.index),
                app.face_text_of(face.index)
            ),
            "tile",
            true,
            face.cell,
            &[
                layout::DEFINITION,
                paint::TILE_DRAW,
                app::HIT_TEST,
                app::PICK_ACTION,
                app::SWAP_ACTION,
            ],
        ),
    }
    if face.remove.holds(x, y) {
        nodes.push_rect(
            if app.title_of(face.index).len() > 4096 {
                format!(
                    "{}\n{}",
                    crate::locale::text("Remove this countdown."),
                    app.title_of(face.index)
                )
            } else {
                crate::locale::message(
                    "Remove {name}",
                    &[("name", &(app.title_of(face.index)).to_string())],
                )
            },
            "button",
            app.clock_controls_ready(),
            face.remove,
            &[paint::TILE_DRAW, app::HIT_TEST, app::REMOVE_ACTION],
        );
        return;
    }
    if face.title.holds(x, y) {
        nodes.push_rect(
            app.title_of(face.index),
            "heading",
            false,
            face.title,
            &[paint::FACE_DRAW],
        );
        return;
    }
    if face.clock.holds(x, y) {
        nodes.push_rect(
            app.face_text_of(face.index),
            "time",
            false,
            face.clock,
            &[paint::FACE_DRAW, layout::DEFINITION],
        );
        return;
    }
    if face.note.holds(x, y) {
        nodes.push_rect(
            app.note_of(face.index),
            "text",
            false,
            face.note,
            &[paint::NOTE_DRAW],
        );
        return;
    }
    if face.detail.holds(x, y) {
        let detail = app.detail_within_of(face.index, face.detail.width);
        if !detail.is_empty() {
            nodes.push_rect(detail, "text", false, face.detail, &[paint::NOTE_DRAW]);
        }
        return;
    }
    if let Some(region) = ring_region(face.ring, x, y) {
        nodes.push(
            match app.tab {
                Tab::Stopwatch => crate::locale::text("The sweep, one turn every minute"),
                Tab::Countdown => crate::locale::text("How much of the countdown has gone"),
            },
            "dial",
            false,
            region,
            &[paint::DIAL_DRAW, layout::DEFINITION],
        );
    }
}

fn tail(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    match &layout.tail {
        Tail::Laps(laps) if laps.area.holds(x, y) => self::laps(app, laps, nodes, x, y),
        Tail::Setter(setter) if setter.area.holds(x, y) => {
            setter
                .tree
                .inspect(nodes, x, y, &crate::setter::Face::at_rest(app));
        }
        _ => {}
    }
}

fn laps(app: &App, laps: &Laps, nodes: &mut Hierarchy, x: f64, y: f64) {
    let count = app.session.stopwatch.laps.len();
    if count == 0 {
        if laps.empty.holds(x, y) {
            nodes.push_rect(
                crate::locale::text(app::NO_LAPS),
                "text",
                false,
                laps.empty,
                &[paint::LAPS_DRAW],
            );
        }
        return;
    }
    let rows = match count {
        1 => crate::locale::text("1 lap").to_owned(),
        _ => crate::locale::message(
            "{count} laps, newest first",
            &[("count", &(count).to_string())],
        ),
    };
    let words = table::Described {
        scrollbar: crate::locale::text("How far down the laps this is"),
        placed: &[layout::DEFINITION],
        scroll: Some(app::SCROLL_ACTION),
        ..table::Described::new(crate::locale::text("Laps"), &rows)
    };
    let columns = layout::lap_columns();
    let Some(Part::Row(index)) = laps.table.inspect(nodes, &columns, None, &words, x, y) else {
        return;
    };
    let number = laps.number_of(index);
    let Some(lap) = number.checked_sub(1) else {
        return;
    };
    let reading = app.session.stopwatch.laps.get(lap).copied().unwrap_or(0);
    let previous = lap
        .checked_sub(1)
        .and_then(|index| app.session.stopwatch.laps.get(index))
        .copied()
        .unwrap_or(0);
    let split = paint::with_hundredths(reading.saturating_sub(previous));
    let total = paint::with_hundredths(app.session.stopwatch.laps.get(lap).copied().unwrap_or(0));
    // The part of the row in sight, which for the one the bottom of the list
    // cuts through is less than all of it.
    let row = laps.table.row(index).intersect(laps.table.body);
    nodes.push_rect(
        crate::locale::message(
            "Lap {number} · {split}",
            &[
                ("number", &(number).to_string()),
                ("split", &(split).to_string()),
            ],
        ),
        "list-item",
        false,
        row,
        &[layout::DEFINITION, paint::LAPS_DRAW],
    );
    laps.table.inspect_cell(
        nodes,
        &columns,
        row,
        x,
        |column| match column {
            layout::NUMBER_COLUMN => number.to_string(),
            layout::SPLIT_COLUMN => split,
            _ => total,
        },
        &[paint::LAPS_DRAW],
    );
}

/// Over-approximates each ring band at its widest edge so the queried point stays inside
/// (inspection drops regions excluding it).
fn ring_region(ring: Rect, x: f64, y: f64) -> Option<WidgetRegion> {
    let outer = f64::from(ring.width.min(ring.height)) / 2.0;
    let inner = outer - f64::from(theme::dial_thickness());
    if inner <= 0.0 {
        return None;
    }
    let centre_x = f64::from(ring.x) + f64::from(ring.width) / 2.0;
    let centre_y = f64::from(ring.y) + f64::from(ring.height) / 2.0;
    // Half-open outer bound (`distance >= outer`) matches `Rect` right/bottom edge exclusivity
    // so the queried point is guaranteed to lie inside one of the returned band spans.
    let distance = (x - centre_x).hypot(y - centre_y);
    if distance < inner || distance >= outer {
        return None;
    }

    let top = centre_y - outer;
    let band_height = outer * 2.0 / f64::from(RING_BANDS);
    let mut spans = Vec::new();
    for index in 0..RING_BANDS {
        let from = top + band_height * f64::from(index);
        let to = from + band_height;
        let nearest = ((centre_y - from).abs()).min((centre_y - to).abs());
        let nearest = if (from..=to).contains(&centre_y) {
            0.0
        } else {
            nearest
        };
        let furthest = (centre_y - from).abs().max((centre_y - to).abs());
        if nearest >= outer {
            continue;
        }
        // Widest where the band comes nearest the middle, and the hole inside
        // it is narrowest where the band is furthest from it.
        let half_outer = (outer * outer - nearest * nearest).max(0.0).sqrt();
        let half_inner = (inner * inner - furthest * furthest).max(0.0).sqrt();
        let band = Rect::new(0, from.floor() as i32, 0, (to.ceil() - from.floor()) as i32);
        if half_inner <= 0.0 {
            spans.push(span(
                (centre_x - half_outer).floor() as i32,
                band,
                (half_outer * 2.0).ceil() as i32,
            ));
        } else {
            let width = (half_outer - half_inner).ceil() as i32;
            spans.push(span((centre_x - half_outer).floor() as i32, band, width));
            spans.push(span((centre_x + half_inner).floor() as i32, band, width));
        }
    }
    (!spans.is_empty()).then_some(WidgetRegion { spans })
}

fn span(x: i32, band: Rect, width: i32) -> WidgetSpan {
    WidgetSpan {
        rectangle: SceneRect::from_logical(Rect::new(x, band.y, width.max(1), band.height.max(1))),
        coverage: u8::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::{inventory, payload};
    use crate::app::{self, Action, Focus, Tab};
    use crate::fixture::{self, AppearanceGuard};
    use crate::format::MINUTE;
    use crate::geom::Rect;
    use crate::layout;
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::widget::{
        build_id, SceneRect, WidgetInspectionPayload as Payload, SCENE_UNITS_PER_PIXEL,
    };

    const CELL: &str = "window/table/list/list-item/cell";
    const HEAD: &str = "window/table/table-header/column-header";
    const DIV: &str = "Divider between the stopwatch and its laps";

    fn run(app: &app::App, p: &[Probe<'_>]) -> Vec<Payload> {
        check_probes(1, p, |x, y| payload(app, x, y))
    }

    #[test]
    fn stopwatch_mode_point_probes_and_lap_table() {
        let empty = fixture::app("inspect-empty");
        let l = layout::compute(&empty);
        let gx = f64::from(l.controls.last().unwrap().area.right() + 20);
        let gap = (gx, f64::from(l.controls[0].area.centre_y()));
        let st = empty.status().text;
        let clk = l.faces[0].clock.middle();
        let emp = l.laps().unwrap().empty.middle();
        let a = run(
            &empty,
            &[
                (clk, "window/group/time", "00:00", false),
                (l.status.middle(), "window/status-bar/text", &st, false),
                (emp, "window/text", app::NO_LAPS, false),
                (gap, "window", "", false),
            ],
        );
        assert!(!a[0].nodes[1].interactive);

        let lapped = fixture::lapped("inspect-laps", 5);
        let l = layout::compute(&lapped);
        let laps = l.laps().unwrap();
        let (t, r0) = (&laps.table, laps.table.row(0));
        let h = |c: usize| t.headings[c].middle();
        let edge = t.cell(layout::TOTAL_COLUMN, t.row(1));
        let ep = (f64::from(edge.x) + 4.0, f64::from(edge.centre_y()));
        let c0 = l.controls[0].area.middle();
        let c1 = l.controls[1].area.middle();
        let grip = l.split.unwrap().grip.middle();
        let s0 = t.cell(layout::SPLIT_COLUMN, r0).middle();
        let n0 = t.cell(layout::NUMBER_COLUMN, r0).middle();
        let t1 = t.cell(layout::TOTAL_COLUMN, laps.row_of(1)).middle();
        let a = run(
            &lapped,
            &[
                (c0, "window/button!", l.controls[0].control.label, true),
                (c1, "window/button", "", true),
                (s0, CELL, "This lap: 00:04.25", false),
                (n0, CELL, "Lap: 5", false),
                (t1, CELL, "Total: 00:04.25", false),
                (ep, CELL, "", false),
                (h(layout::NUMBER_COLUMN), HEAD, app::LAP_HEADING, false),
                (h(layout::SPLIT_COLUMN), HEAD, app::SPLIT_HEADING, false),
                (h(layout::TOTAL_COLUMN), HEAD, app::TOTAL_HEADING, false),
                (grip, "window/separator", DIV, true),
            ],
        );
        assert_app_sources(&a[1], seeddesk_app_drawing::package_file!("src/"), false);
        assert_nested(&a[2]);
        assert_eq!(labels(&a[2])[1..3], ["Laps", "5 laps, newest first"]);
        assert!(a[2].nodes[3].label.starts_with("Lap 5"));
        assert!(a[2].nodes.iter().all(|n| !n.interactive));
        assert_eq!(a[4].nodes[3].label, "Lap 1 · 00:04.25");

        let mut sc = fixture::lapped("inspect-scroll", 60);
        sc.scroll_by(10);
        let bar = layout::compute(&sc).laps().unwrap().table.bar;
        let below = Rect::new(bar.track.x, bar.thumb.bottom() + 4, bar.track.width, 2);
        const THUMB: &str = "window/table/scrollbar/scrollbar-thumb!";
        let b = run(
            &sc,
            &[
                (bar.thumb.middle(), THUMB, "Row 11 of 60", true),
                (below.middle(), "window/table/scrollbar", "", true),
            ],
        );
        let n = &b[0].nodes[2];
        assert!(n.label == "How far down the laps this is" && n.interactive);
    }

    #[test]
    fn countdown_mode_point_probes_and_wire_schema() {
        let mut app = fixture::app("inspect-countdown");
        app.tab = Tab::Countdown;
        fixture::rename(&mut app, 0, "Pasta".to_owned());
        app.now = 3_600_000;
        app.run_countdown(5 * MINUTE);
        app.field.set("12:30");
        app.name_field.set("Pasta");
        let l = layout::compute(&app);
        let (f, s) = (l.faces[0], l.setter().unwrap());
        let rm = f.remove.middle();
        const SPAN: &str = "Started at 01:00 · ends at 01:05";
        const TB: &str = "window/tile/button";
        const TBA: &str = "window/tile/button!";
        let a = run(
            &app,
            &[
                (f.title.middle(), "window/tile/heading", "Pasta", false),
                (f.detail.middle(), "window/tile/text", SPAN, false),
                (f.note.middle(), "window/tile/text", "of 5 minutes", false),
                (rm, TBA, "Remove Pasta", true),
                (s.field().middle(), "", "12:30", true),
                (s.name_field().middle(), "!", "Pasta", true),
                (s.chip(2).middle(), "", "5 min", true),
                (s.chip(0).middle(), "", "1 min", true),
            ],
        );
        assert!(a[0].nodes[1].label == "Pasta · 05:00" && a[0].nodes[1].interactive);
        let last_roles = [4, 5, 6].map(|i| a[i].nodes.last().unwrap().role);
        assert_eq!(last_roles, ["text-field", "text-field", "button"]);

        let last = a[7].nodes.len() - 1;
        let enc = assert_wire_schema(&a[7], last, SceneRect::from_logical(s.chip(0)), 4096);
        let srcs = enc["nodes"][last]["sources"].as_array().unwrap();
        let pkg = seeddesk_app_drawing::package_file!("");
        assert!(srcs[0]["file"].as_str().unwrap().starts_with(pkg));
        assert_eq!(srcs[0]["purpose"], "definition");
        let lay = |x: &serde_json::Value| x["file"].as_str().is_some_and(|p| p.contains("layout/"));
        assert!(srcs.iter().any(|x| x["purpose"] == "draw" && lay(x)));

        app.run_countdown(10 * MINUTE);
        app.add_countdown();
        app.focus = None;
        let l = layout::compute(&app);
        assert_eq!(l.faces.len(), 2);
        let (c0, c1) = (l.faces[0].clock.middle(), l.faces[1].clock.middle());
        let r1 = l.faces[1].remove.middle();
        let m = run(
            &app,
            &[
                (c0, "window/tile/time", "10:00", false),
                (c1, "window/tile/time", "10:00", false),
                (r1, TB, "Remove Countdown", true),
            ],
        );
        assert_eq!(m[0].nodes[1].label, "Pasta · 10:00");
        assert_eq!(m[1].nodes[1].label, "Countdown · 10:00");
    }

    #[test]
    fn ring_geometry_edges_and_live_tab_tracking() {
        let mut app = fixture::app("inspect-ring");
        let r = layout::compute(&app).faces[0].ring;
        let (mx, my) = r.middle();
        let top = (mx, f64::from(r.y) + 2.0);
        let a = run(&app, &[(top, "window/group/dial", "*sweep*", false)]);
        assert!(a[0].nodes.last().unwrap().region.spans.len() > 1);
        let hit = |app: &app::App, x, y| roles(&payload(app, x, y).unwrap()).contains(&"dial");
        assert!(!hit(&app, mx, my) && !hit(&app, mx, f64::from(r.bottom())));
        assert!(hit(&app, mx, f64::from(r.bottom() - 1)) && app.target_at(top.0, top.1).is_none());

        app.act(Action::StartStop);
        app.tab = Tab::Countdown;
        run(&app, &[(top, "window/tile/dial", "*countdown*", false)]);
        let ok =
            app.hovered().is_none() && app.target_at(top.0, top.1) == Some(app::Target::Tile(0));
        assert!(ok);

        app.add_countdown();
        app.focus = None;
        let thick = crate::theme::dial_thickness();
        for f in &layout::compute(&app).faces {
            let (cx, cy) = f.ring.middle();
            let rad = f64::from(f.ring.width.min(f.ring.height) - thick) / 2.0;
            for step in 0..72 {
                let ang = f64::from(step) * std::f64::consts::TAU / 72.0;
                assert!(hit(&app, cx + rad * ang.sin(), cy - rad * ang.cos()));
            }
        }
    }

    #[test]
    fn out_of_bounds_grid_sweep_and_message_size_contract() {
        let mut app = fixture::lapped("inspect-sweep", 120);
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));
        for _ in 0..100 {
            app.add_countdown();
        }
        fixture::rename(&mut app, 3, "x".repeat(80));
        (app.focus, app.now) = (None, 90_000);
        let sz = (app.width, app.height);
        for tab in [Tab::Stopwatch, Tab::Countdown] {
            app.tab = tab;
            assert_grid(sz, (5, 5), 4096, false, |x, y| payload(&app, x, y));
        }
    }

    #[test]
    fn lap_inventory_divider_focus_and_truncation() {
        let mut app = fixture::lapped("inspect-lap-inventory", 60);
        let full = inventory(&app, 128);
        assert!(full.nodes_complete);
        assert_inventory(&full, |x, y| payload(&app, x, y));
        for h in [app::LAP_HEADING, app::SPLIT_HEADING, app::TOTAL_HEADING] {
            let _ = find(&full, "column-header", h);
        }
        for (r, l) in [
            ("table", "Laps"),
            ("scrollbar", "How far down the laps this is"),
            ("scrollbar-thumb", "Row 1 of 60"),
            ("cell", "Lap: 60"),
            ("list-item", "Lap 60 *"),
        ] {
            let _ = find(&full, r, l);
        }
        assert_truncation(&full, &inventory(&app, 3), 3);

        assert!(app.divider_key(seeddesk_app_widgets::keys::Key::F8, false));
        let obs = inventory(&app, 128);
        assert_inventory(&obs, |x, y| payload(&app, x, y));
        let sep = find(&obs, "separator", "").interaction;
        assert!(sep.focused == Some(true) && !sep.supports_press);
        app.tab = Tab::Countdown;
        assert!(find_opt(&inventory(&app, 128), "separator", "").is_none());
    }

    #[test]
    fn countdown_inventory_state_and_tab_press_roundtrip() {
        let mut app = fixture::app("inspect-inventory");
        app.tab = Tab::Countdown;
        app.name_field.set("Tea");
        app.field.set("4:00");
        app.focus = Some(Focus::Name);
        let si = inventory(&app, 10_000);
        let name = find(&si, "text-field", "Tea");
        let len_f = find(&si, "text-field", "4:00").interaction.focused;
        assert!(
            name.interaction.focused == Some(true) && name.value.is_some() && len_f == Some(false)
        );
        let grp = si
            .nodes
            .iter()
            .position(|n| n.label == "The countdown's settings")
            .unwrap();
        let id = Some("countdown-preset-0");
        let chip = si
            .nodes
            .iter()
            .find(|n| n.control_id.as_deref() == id)
            .unwrap();
        assert!(chip.label == "1 min" && chip.parent.is_some_and(|p| p >= grp));

        app.add_countdown();
        fixture::rename(&mut app, 1, "Tea".to_owned());
        app.field.set("05:00");
        app.focus = Some(Focus::Length);
        let inv = inventory(&app, 128);
        assert!(inv.nodes_complete && inv.build_id == build_id());
        assert_inventory(&inv, |x, y| payload(&app, x, y));
        let it = |r, l| find(&inv, r, l).interaction;
        let (cd, sw) = (it("tab", "Countdown"), it("tab", "Stopwatch"));
        assert!(cd.selected == Some(true) && cd.supports_press && sw.selected == Some(false));
        let (len, tf) = (it("text-field", "05:00"), it("text-field", "Tea"));
        assert!(len.focused == Some(true) && len.enabled && len.supports_press);
        assert_eq!(tf.focused, Some(false));
        let clr = it("button", app::CLEAR);
        assert!(clr.interactive && !clr.enabled && !clr.supports_press);
        assert!(it("button", app::ADD).enabled);
        let _ = (find(&inv, "", "1 hour"), find(&inv, "button", "Remove Tea"));
        assert_eq!(inv.nodes.iter().filter(|n| n.role == "tile").count(), 2);
        let (tea, cd0) = (it("tile", "Tea*"), it("tile", "Countdown*"));
        assert!(tea.selected == Some(true) && tea.supports_press && cd0.selected == Some(false));

        let mut win = fixture::window(fixture::app("inspect-inventory-press"));
        let before = inventory(&win, 128);
        let tab = find(&before, "tab", "Countdown");
        let ti = tab.interaction;
        assert!(ti.selected == Some(false) && ti.enabled && ti.supports_press);
        let (x, y) = node_center(tab);
        win.click(x, y);
        let after = inventory(&win, 128);
        assert!(after.nodes_complete);
        assert_inventory(&after, |x, y| payload(&win, x, y));
        assert!(find(&after, "tab", "Countdown").interaction.selected == Some(true));
        assert!(find(&after, "tab", "Stopwatch").interaction.selected == Some(false));
    }

    #[test]
    fn appearance_migration_rebuilds_existing_and_new_countdown_targets() {
        use seeddesk_ui::appearance::{InterfaceFont, Snapshot, TextSize};
        let _reset = AppearanceGuard::adopt(Snapshot::default());
        let mut existing = fixture::window(fixture::app("appearance-existing"));
        let orig = layout::compute(&existing).tabs.of(Tab::Countdown).height;
        let mut sel = Snapshot::default();
        sel.preferences.interface_font = InterfaceFont::Serif;
        sel.preferences.text_size = TextSize::from_percent(130);
        existing.change_appearance(sel);
        let mut later = fixture::window(fixture::app("appearance-later"));
        for app in [&mut existing, &mut later] {
            let area = layout::compute(app).tabs.of(Tab::Countdown);
            assert!(area.height > orig);
            app.click_in(area);
            assert_eq!(app.tab, Tab::Countdown);
            let obs = inventory(app, 128);
            let tab = find(&obs, "tab", "Countdown");
            assert!(obs.nodes_complete && tab.interaction.selected == Some(true));
            let h = tab.region.spans[0].rectangle.height;
            assert_eq!(h, area.height * SCENE_UNITS_PER_PIXEL);
            let start = find(&obs, "button", "Start").interaction;
            assert!(start.enabled && start.supports_press);
        }
    }

    #[test]
    fn chime_checkbox_reports_checked_state_in_english_and_german() {
        let mut app = fixture::app("inspect-chime-checkbox");
        let on = inventory(&app, 128);
        assert_inventory(&on, |x, y| payload(&app, x, y));
        let chime = find(&on, "checkbox", "Chime");
        assert_eq!(chime.interaction.checked, Some(true));
        assert!(chime.interaction.enabled && chime.interaction.supports_press);

        app.toggle_chime();
        let off = inventory(&app, 128);
        assert_inventory(&off, |x, y| payload(&app, x, y));
        let chime_off = find(&off, "checkbox", "Chime");
        assert_eq!(chime_off.interaction.checked, Some(false));

        seeddesk_app_services::regional::with_preferences(&fixture::german(), || {
            let de = inventory(&app, 128);
            assert_inventory(&de, |x, y| payload(&app, x, y));
            let de_chime = find(&de, "checkbox", "Signalton");
            assert_eq!(de_chime.interaction.checked, Some(false));
            let needed = seeddesk_app_widgets::controls::check_box_width(
                &app.text,
                crate::locale::text(app::CHIME),
                crate::theme::button_height(),
            );
            assert!(
                layout::compute(&app).tabs.chime.width >= needed,
                "German Signalton checkbox must fit without truncation"
            );
            assert_eq!(crate::locale::text(app::CLEAR), "Zurücksetzen");
        });
    }
}
