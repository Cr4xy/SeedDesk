//! Answering one **Point at...** query.
//!
//! Every answer is built from [`crate::layout`] — the same functions the
//! painter and the pointer read — so the hierarchy reported for a point is the
//! thing that was really drawn there and the box highlighted round it is really
//! where it is. A level that does not hold the queried point is never reported;
//! [`Hierarchy::finish`] checks that last, and answers nothing at all rather
//! than something untrue about where a control is.
//!
//! No location is stamped in this file. Every one of them is a `const` written
//! beside the code that really defines the thing, draws it, tests a point
//! against it, or acts on it — including, for a reading, the probe function
//! that read that kernel file. Pointing at "Logical block size" therefore
//! arrives at the code that read `queue/logical_block_size` rather than back at
//! this description of the window.

use crate::app::{App, Control, Line};
use crate::geom::Rect;
use crate::layout::{self, Frame};
use crate::paint;
use crate::report::Group;
use seeddesk_app_drawing::widget::{Hierarchy, WidgetInspectionPayload};
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::split_pane;

const DIVIDER: split_pane::Described<'static> = split_pane::Described {
    first: "the kinds of device",
    second: "the readings",
    placed: layout::SIDEBAR_SPLIT,
};

/// Describes an app foreground overlay (`tooltip` or `copy_menu`) when it covers `(x, y)`, so
/// the shell inspects it before the command toolbar beneath it.
pub fn foreground_payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let window = Rect::new(0, 0, app.width, app.height);
    if !x.is_finite() || !y.is_finite() || !window.holds(x, y) {
        return None;
    }
    if let Some(popup) = &app.tooltip.popup {
        if popup.area.holds(x, y) {
            return payload(app, x, y);
        }
    }
    if let Some(menu) = layout::copy_menu(app) {
        if menu.placed.holds(x, y) {
            return payload(app, x, y);
        }
    }
    None
}

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let window = Rect::new(0, 0, app.width, app.height);
    if !x.is_finite() || !y.is_finite() || !window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        crate::locale::text("Hardware Inspector window"),
        "window",
        false,
        window,
        &[layout::FRAME_DEFINITION, paint::WINDOW_DRAW],
    );
    if let Some(popup) = &app.tooltip.popup {
        if popup.inspect(&mut nodes, x, y, crate::tooltip::DEFINITION) {
            return nodes.finish(x, y);
        }
    }
    if let Some(menu) = layout::copy_menu(app) {
        if menu.placed.holds(x, y) {
            seeddesk_app_widgets::menu::inspect(
                &mut nodes,
                &menu.placed,
                &menu.rows,
                crate::locale::text("Copy section"),
                x,
                y,
                &[layout::COPY_MENU_DEFINITION, paint::COPY_MENU_DRAW],
                |_| {
                    vec![
                        layout::COPY_MENU_DEFINITION,
                        paint::COPY_MENU_DRAW,
                        App::HIT_TEST,
                        App::PRESS_ACTION,
                    ]
                },
            );
            return nodes.finish(x, y);
        }
    }
    let frame = layout::frame(app);
    if frame.split.inspect(&mut nodes, DIVIDER, x, y) {
        return nodes.finish(x, y);
    }
    if frame.toolbar.holds(x, y) {
        toolbar(app, &frame, &mut nodes, x, y);
    } else if frame.status.holds(x, y) {
        paint::status_bar(app, &frame).inspect(
            &mut nodes,
            x,
            y,
            &[layout::FRAME_DEFINITION, paint::STATUS_DEFINITION],
        );
    } else if frame.sidebar.holds(x, y) {
        sidebar(app, &frame, &mut nodes, x, y);
    } else if frame.detail.holds(x, y) {
        detail(app, &frame, &mut nodes, x, y);
    }
    nodes.finish(x, y)
}

fn toolbar(app: &App, frame: &Frame, nodes: &mut Hierarchy, x: f64, y: f64) {
    nodes.push_rect(
        crate::locale::text("Toolbar"),
        "toolbar",
        false,
        frame.toolbar,
        &[layout::FRAME_DEFINITION, paint::TOOLBAR_DRAW],
    );
    let words = find_bar::BoxWords {
        label: crate::locale::text("Search every reading"),
        placed: layout::FRAME_DEFINITION,
        action: App::PRESS_ACTION,
    };
    if find_bar::inspect_box(nodes, &frame.search, app.search.field(), &words, x, y) {
        return;
    }
    if frame.gaps.holds(x, y) {
        nodes.push_rect(
            if app.show_gaps {
                crate::locale::text("Hide gaps")
            } else {
                crate::locale::text("Show gaps")
            },
            "button",
            true,
            frame.gaps,
            &[paint::BUTTON_DRAW, App::HIT_TEST, App::PRESS_ACTION],
        );
        return;
    }
    if frame.refresh.holds(x, y) {
        nodes.push_rect(
            crate::locale::text("Read again"),
            "button",
            true,
            frame.refresh,
            &[paint::BUTTON_DRAW, App::HIT_TEST, App::PRESS_ACTION],
        );
        return;
    }
    if frame.copy.holds(x, y) {
        nodes.push_rect(
            crate::locale::text("Copy section"),
            "button",
            true,
            frame.copy,
            &[paint::BUTTON_DRAW, App::HIT_TEST, App::PRESS_ACTION],
        );
        return;
    }
    if frame.title.holds(x, y) {
        nodes.push_rect(
            app.display_title().into_owned(),
            "heading",
            false,
            frame.title,
            &[paint::TOOLBAR_DRAW],
        );
    }
}

fn sidebar(app: &App, frame: &Frame, nodes: &mut Hierarchy, x: f64, y: f64) {
    nodes.push_rect(
        crate::locale::text("Kinds of device"),
        "list",
        false,
        frame.sidebar,
        &[layout::FRAME_DEFINITION, paint::SIDEBAR_DRAW],
    );
    if frame.sidebar_bar.track.holds(x, y) {
        scrollbar(
            nodes,
            crate::locale::text("Sidebar scrollbar"),
            frame.sidebar_bar.track,
            frame.sidebar_bar.thumb,
            x,
            y,
        );
        return;
    }
    app.tree.inspect(
        nodes,
        &app.tree_layout(),
        crate::locale::text("Device groups"),
        x,
        y,
    );
}

fn detail(app: &App, frame: &Frame, nodes: &mut Hierarchy, x: f64, y: f64) {
    nodes.push_rect(
        crate::locale::text("Readings"),
        "list",
        false,
        frame.detail,
        &[layout::FRAME_DEFINITION, App::PAGE_DEFINITION],
    );
    if frame.detail_bar.track.holds(x, y) {
        scrollbar(
            nodes,
            crate::locale::text("Readings scrollbar"),
            frame.detail_bar.track,
            frame.detail_bar.thumb,
            x,
            y,
        );
        return;
    }
    let hovered = app.hovered_at(x, y);
    if let Some(Control::JumpSection(cat)) = hovered {
        let empty = layout::empty_search(frame, app);
        if let Some((_, label, rect)) = empty.jumps.into_iter().find(|(index, _, _)| *index == cat)
        {
            nodes.push_rect(
                label,
                "button",
                true,
                rect,
                &[
                    layout::JUMP_DEFINITION,
                    paint::BUTTON_DRAW,
                    App::HIT_TEST,
                    App::PRESS_ACTION,
                ],
            );
        }
        return;
    }
    let Some(Control::Line(index) | Control::OpenRow(index)) = hovered else {
        return;
    };
    let Some(placed) = app.lines.get(index) else {
        return;
    };
    let Some(category) = app.report.categories.get(app.selected) else {
        return;
    };
    let row = layout::line_row(frame, app, index);
    match placed.line {
        Line::Heading { group } => {
            let Some(group) = category.groups.get(group) else {
                return;
            };
            // The heading's own source is the probe that produced this panel,
            // which is where somebody following the report wants to arrive.
            nodes.push_rect(
                group.display_title().into_owned(),
                "heading",
                false,
                row,
                &[paint::HEADING_DRAW, group.source],
            );
            note(nodes, app, group, row, x, y);
        }
        Line::Reading {
            group, row: which, ..
        } => {
            let Some(group) = category.groups.get(group) else {
                return;
            };
            let Some(reading) = group.rows.get(which) else {
                return;
            };
            nodes.push_rect(
                format!("{}: {}", reading.display_label(), reading.display_value()),
                "list-item",
                false,
                row,
                &[paint::READING_DRAW, App::HIT_TEST, group.source],
            );
            let (label, value, action) =
                layout::reading_parts(row, &app.text, reading.target.is_some());
            if !action.is_empty() && action.holds(x, y) {
                nodes.push_rect(
                    crate::locale::text("Open"),
                    "button",
                    true,
                    action.intersect(frame.detail_list),
                    &[
                        layout::READING_DEFINITION,
                        paint::BUTTON_DRAW,
                        App::HIT_TEST,
                        App::PRESS_ACTION,
                        group.source,
                    ],
                );
            } else if label.holds(x, y) {
                nodes.push_rect(
                    reading.display_label().into_owned(),
                    "text",
                    false,
                    label,
                    &[
                        layout::READING_DEFINITION,
                        paint::READING_DRAW,
                        group.source,
                    ],
                );
            } else if value.holds(x, y) {
                for (area, line) in layout::value_rows(frame, app, index) {
                    if !area.holds(x, y) {
                        continue;
                    }
                    nodes.push_rect(
                        line,
                        if reading.bar.is_some() {
                            "meter"
                        } else {
                            "text"
                        },
                        false,
                        area.intersect(frame.detail_list),
                        &[
                            layout::READING_DEFINITION,
                            paint::READING_DRAW,
                            group.source,
                        ],
                    );
                }
            }
        }
        Line::Gap => {}
    }
}

fn scrollbar(nodes: &mut Hierarchy, label: &str, track: Rect, thumb: Rect, x: f64, y: f64) {
    nodes.push_rect(
        label,
        "scrollbar",
        true,
        track,
        &[paint::SCROLLBAR_DRAW, App::HIT_TEST, App::PRESS_ACTION],
    );
    if thumb.holds(x, y) {
        nodes.push_rect(
            crate::locale::text("Scrollbar thumb"),
            "scrollbar-thumb",
            false,
            thumb,
            &[layout::THUMB_DEFINITION, paint::SCROLLBAR_DRAW],
        );
    }
}

fn note(nodes: &mut Hierarchy, app: &App, group: &Group, row: Rect, x: f64, y: f64) {
    let Some(text) = &group.note else {
        return;
    };
    let (_, area) = layout::heading(row, &app.text, Some(text.as_str()));
    if !area.is_empty() && area.holds(x, y) {
        nodes.push_rect(
            text.clone(),
            "text",
            false,
            area,
            &[paint::HEADING_DRAW, group.source],
        );
    }
}

pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::{inventory_is_rect as is_rect, inventory_probe as probe};
    let layout = layout::frame(app);
    let mut points = Vec::new();
    let window = layout.window;
    probe!(
        &mut points,
        window,
        window,
        layout.toolbar,
        layout.title,
        layout.search.area,
        layout.search.text,
        layout.search.clear.unwrap_or(Rect::EMPTY),
        layout.gaps,
        layout.refresh,
        layout.copy,
        layout.status,
        layout.sidebar,
        layout.sidebar_bar.track,
        layout.sidebar_bar.thumb,
        layout.detail,
        layout.detail_bar.track,
        layout.detail_bar.thumb,
        layout.split.grip
    );
    for area in paint::status_bar(app, &layout).areas() {
        probe!(&mut points, window, area);
    }
    if let Some(popup) = &app.tooltip.popup {
        probe!(&mut points, window, popup.area);
    }
    let copy_menu = layout::copy_menu(app);
    if let Some(menu) = &copy_menu {
        probe!(
            &mut points,
            window,
            menu.placed.panel,
            menu.placed.bar.track,
            menu.placed.bar.thumb
        );
        for row in &menu.placed.rows {
            probe!(&mut points, window, *row);
        }
    }
    let tree = app.tree_layout();
    for row in &tree.rows {
        probe!(&mut points, window, row.visible, row.disclosure);
    }
    if app.lines.is_empty() {
        for (_, _, rect) in layout::empty_search(&layout, app).jumps {
            probe!(&mut points, window, rect);
        }
    } else {
        let first = app
            .lines
            .partition_point(|placed| placed.bottom() <= app.detail_scroll.pixels());
        let category = app.report.categories.get(app.selected);
        for index in first..app.lines.len() {
            let row = layout::line_row(&layout, app, index);
            if row.y >= layout.detail_list.bottom() {
                break;
            }
            let linked = match app.lines[index].line {
                Line::Reading {
                    group, row: which, ..
                } => category
                    .and_then(|c| c.groups.get(group))
                    .and_then(|g| g.rows.get(which))
                    .is_some_and(|r| r.target.is_some()),
                _ => false,
            };
            let (name, value, action) = layout::reading_parts(row, &app.text, linked);
            probe!(
                &mut points,
                window,
                row.intersect(layout.detail_list),
                name.intersect(layout.detail_list),
                value.intersect(layout.detail_list),
                action.intersect(layout.detail_list)
            );
            for (area, _) in layout::value_rows(&layout, app, index) {
                probe!(&mut points, window, area.intersect(layout.detail_list));
            }
        }
    }
    seeddesk_app_ui::inventory::collect(
        seeddesk_app_drawing::widget::build_id(),
        max_nodes,
        points,
        |x, y| payload(app, x, y),
        &[],
        |node| {
            if node.role == split_pane::ROLE {
                return split_pane::interaction(app.sidebar_split.has_keys());
            }
            let mut state = node.interaction();
            if let Some(menu) = &copy_menu {
                if node.role == "menu-item" {
                    if let Some(open) = &app.copy_menu {
                        state.selected = Some(menu.rows.iter().enumerate().any(|(index, row)| {
                            matches!(row, seeddesk_app_widgets::menu::Row::Item(item)
                                if Some(item.action) == open.highlighted && is_rect!(node, menu.placed.rows[index]))
                        }));
                    }
                } else if node.interactive
                    && !(node.role == "scrollbar" && is_rect!(node, menu.placed.bar.track))
                {
                    state.enabled(false);
                }
            } else if node.role == "button" && is_rect!(node, layout.copy) {
                state.enabled(app.shown() > 0);
            }
            if node.role == "text-field" {
                state.focused = Some(app.focus == crate::app::Focus::Search);
            }
            if is_rect!(node, layout.gaps) && node.role == "button" {
                state.checked = Some(app.show_gaps);
            }
            for row in &tree.rows {
                if node.role == "tree-item" && is_rect!(node, row.visible) {
                    let facts = app.tree.interaction(&row.id);
                    state.selected = facts.selected;
                    state.expanded = facts.expanded;
                }
            }
            state
        },
    )
}

#[cfg(test)]
mod tests {
    use super::payload;
    use crate::app::{tests::app as mk_app, App, Line};
    use crate::layout;
    use crate::scratch::centre;
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{SceneRect, WidgetInspectionPayload as Payload, WidgetNode};
    use seeddesk_app_widgets::split_pane;

    fn extra(a: &Payload) {
        assert!(a.nodes[0].role == "window" && a.nodes.iter().all(|n| !n.label.trim().is_empty()));
        assert_app_sources(a, pf!("src/"), true);
        let mut spans = a.nodes.iter().flat_map(|n| &n.region.spans);
        assert!(spans.all(|s| s.rectangle.width > 0 && s.rectangle.height > 0));
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        let out = check_probes(1, p, |x, y| payload(app, x, y));
        out.iter().for_each(extra);
        out
    }
    fn last(p: &Payload) -> &WidgetNode {
        p.nodes.last().unwrap()
    }
    fn pt(x: i32, y: i32) -> (f64, f64) {
        (f64::from(x), f64::from(y))
    }

    #[test]
    fn chrome_sidebar_readings_search_scrollbar_divider_status_and_wire_schema() {
        let (mut app, _s) = mk_app("inspect-chrome");
        let fr = layout::frame(&app);
        let cat1 = layout::category_row(&fr, &app, 1);
        let st = crate::paint::status_bar(&app, &fr);
        let st_txt = crate::paint::status_text(&app);
        let hint = crate::paint::hint_text(&app);
        let div_r = format!("window/{}", split_pane::ROLE);
        const DIV: &str = "Divider between the kinds of device and the readings";
        let gy = fr.split.grip.centre_y();
        let (g0, g1) = (pt(fr.split.grip.x, gy), pt(fr.split.grip.right() - 1, gy));
        let cat_t = &app.report.categories[1].title;
        let ps = [
            (
                centre(cat1),
                "window/list/tree/tree-item",
                cat_t.as_str(),
                true,
            ),
            (centre(fr.refresh), "", "Read again", true),
            (centre(fr.gaps), "", "Hide gaps", true),
            (centre(fr.search.text), "", "", true),
            (centre(st.message), "window/status-bar/text", &st_txt, false),
            (centre(st.detail), "window/status-bar/text", &hint, false),
            (g0, &div_r, DIV, true),
            (g1, &div_r, DIV, true),
        ];
        let a = run(&app, &ps);
        assert_eq!(a[0].nodes[3].sources, seeddesk_app_widgets::tree::SOURCES);
        let rlast = a[1].nodes.len() - 1;
        assert!(a[1].nodes[rlast].role == "button" && last(&a[2]).role == "button");
        assert_wire_schema(
            &a[1],
            rlast,
            SceneRect::from_logical(fr.refresh),
            256 * 1024,
        );
        assert!(last(&a[3]).role == "text-field" && a[4].nodes[1].label == "Status bar");
        assert!(a[6].nodes[1].sources[0] == layout::SIDEBAR_SPLIT);
        assert!(a[7].nodes[1].sources[0] == layout::SIDEBAR_SPLIT);

        app.sidebar_split.take_keys();
        let div = find(&super::inventory(&app, 128), split_pane::ROLE, "").interaction;
        assert!(div.focused == Some(true) && !div.supports_press);

        app.select_id("storage");
        let r_idx = app
            .lines
            .iter()
            .position(|l| matches!(l.line, Line::Reading { .. }))
            .unwrap();
        let (lbl_r, _) = layout::reading(layout::line_row(&layout::frame(&app), &app, r_idx));
        let rd = run(&app, &[(centre(lbl_r), "", "", false)]);
        let rn = last(&rd[0]);
        assert_eq!(rn.role, "text");
        assert!(rn
            .sources
            .iter()
            .any(|s| s.path() == pf!("src/probe/storage.rs")));

        app.select_id("processor");
        let fr_p = layout::frame(&app);
        let h_row = layout::line_row(&fr_p, &app, 0);
        let g_idx = app.lines.iter().position(|l| l.line == Line::Gap).unwrap();
        let g_row = layout::line_row(&fr_p, &app, g_idx);
        let hp = pt(h_row.x + 20, h_row.centre_y());
        let gp = pt(g_row.x + 20, g_row.centre_y());
        let pr = run(&app, &[(hp, "", "", false), (gp, "window/list", "", false)]);
        let hn = last(&pr[0]);
        assert_eq!(hn.role, "heading");
        assert!(hn
            .sources
            .iter()
            .any(|s| s.path() == pf!("src/probe/cpu.rs")));

        app.select_longest();
        let bar = layout::frame(&app).detail_bar;
        assert!(!bar.thumb.is_empty());
        let sb = run(&app, &[(centre(bar.thumb), "", "", false)]);
        let n = sb[0].nodes.len();
        assert!(sb[0].nodes[n - 2].role == "scrollbar" && sb[0].nodes[n - 2].interactive);
        assert_eq!(sb[0].nodes[n - 1].role, "scrollbar-thumb");
        let below = bar.thumb.bottom() + 2;
        if below < bar.track.bottom() {
            let p = [(pt(bar.track.x + bar.track.width / 2, below), "", "", true)];
            assert_eq!(last(&run(&app, &p)[0]).role, "scrollbar");
        }

        app.show_gaps = false;
        app.search.set_focused(true);
        app.search_for("nvme");
        let clear = layout::frame(&app).search.clear.unwrap();
        let sr = centre(fr.search.text);
        let q = [
            (centre(fr.gaps), "", "Show gaps", true),
            (sr, "", "Search every reading: nvme", true),
            (centre(clear), "", "Empty the search box", true),
        ];
        run(&app, &q);
    }

    #[test]
    fn inventory_copy_menu_and_wrapped_value_tail() {
        let (mut app, _s) = mk_app("inspect-copy-menu");
        let i0 = super::inventory(&app, 128);
        assert_inventory(&i0, |x, y| payload(&app, x, y));
        for r in ["button", "text-field", "tree-item"] {
            let _ = find(&i0, r, "");
        }
        app.select_id("storage");
        let i1 = super::inventory(&app, 256);
        let cp = find(&i1, "button", "Copy section");
        assert!(cp.interaction.supports_press);
        let idx = app
            .lines
            .iter()
            .position(|l| matches!(l.line, Line::Reading { .. }))
            .unwrap();
        let expected = app.capture_copy_line(idx).unwrap();
        let (x, y) = centre(layout::line_row(&layout::frame(&app), &app, idx));
        app.pointer_moved(x, y);
        assert!(app.secondary_press() && app.copy_menu.is_some());
        let Line::Reading { group, row, .. } = app.lines[idx].line else {
            unreachable!()
        };
        app.report.categories[app.selected].groups[group].rows[row].value =
            "a newer reading".into();
        app.rebuild();
        let im = super::inventory(&app, 256);
        assert_inventory(&im, |x, y| payload(&app, x, y));
        for lbl in ["Copy value", "Copy this reading", "Copy section"] {
            assert!(find(&im, "menu-item", lbl).interaction.supports_press);
        }
        let mut btns = im.nodes.iter().filter(|n| n.role == "button");
        assert!(btns.all(|n| !n.interaction.supports_press));
        assert!(app.run_table_command(8) && app.take_copy_request() == Some(expected));

        let (mut ta, _s2) = mk_app("inspect-value-tail");
        let orig = format!("{}TAIL-é界", "verylongidentifier".repeat(100));
        ta.report.categories[0].groups[0].rows[0].value = orig.clone();
        let (mw, mh) = (
            crate::theme::MINIMUM_WIDTH as i32,
            crate::theme::MINIMUM_HEIGHT as i32,
        );
        ta.resized(mw, mh);
        ta.rebuild();
        let idx = ta
            .lines
            .iter()
            .position(|l| {
                matches!(
                    l.line,
                    Line::Reading {
                        group: 0,
                        row: 0,
                        ..
                    }
                )
            })
            .unwrap();
        let exp = ta.value_lines[&(0, 0)].last().unwrap().clone();
        assert!(exp.ends_with("TAIL-é界"));
        let last_r = layout::value_rows(&layout::frame(&ta), &ta, idx)
            .last()
            .unwrap()
            .0;
        let off = (last_r.bottom() - layout::frame(&ta).detail_list.bottom()).max(0) as usize;
        ta.detail_scroll = seeddesk_app_widgets::scroll_view::ScrollView::at(off);
        let tail = layout::value_rows(&layout::frame(&ta), &ta, idx)
            .last()
            .unwrap()
            .0;
        run(&ta, &[(centre(tail), "", &exp, false)]);
        let _ = find(&super::inventory(&ta, 128), "", &exp);
        assert_eq!(ta.report.categories[0].groups[0].rows[0].value, orig);
    }

    #[test]
    fn out_of_bounds_and_full_window_grid_sweep() {
        let (mut app, _s) = mk_app("inspect-everywhere");
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));
        app.select_id("processor");
        assert_grid((app.width, app.height), (11, 7), 0, true, |x, y| {
            let a = payload(&app, x, y)?;
            extra(&a);
            Some(a)
        });
    }
}
