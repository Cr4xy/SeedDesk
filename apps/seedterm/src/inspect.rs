//! Inspection for "Point at...": walks the same Layout as painting and pointer routing so unshown
//! controls are never reported.
//! Every reported location must come from a const beside the real painter, hit test, or
//! handler—never from this file.

use crate::app::{self, App};
use crate::geom::Rect;
use crate::layout::{self, Layout};
use crate::paint;
use crate::screen;
use seeddesk_app_drawing::widget::{Hierarchy, WidgetInspectionPayload};
use seeddesk_app_services::regional;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::tabs::Described;

/// Describe what stands at one surface-local logical point.
#[must_use]
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let scale = app.scale.max(1);
    // The compositor asks in logical pixels and this window is measured in the
    // buffer's own, so the point crosses once, here.
    let (device_x, device_y) = (x * f64::from(scale), y * f64::from(scale));
    let layout = layout::compute(app);
    let mut nodes = Hierarchy::device(scale);
    nodes.push_rect(
        window_label(app),
        "window",
        false,
        layout.window,
        &[paint::WINDOW_DRAW, layout::WINDOW_LAYOUT],
    );
    describe(app, &layout, &mut nodes, device_x, device_y);
    nodes.finish(x, y)
}

fn window_label(app: &App) -> String {
    app.tab()
        .map_or_else(|| "SeedTerm".to_owned(), |tab| tab.title().to_owned())
}

fn describe(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    // The question a close asks stands over the whole window, so it is the
    // only thing an answer can describe: reporting a tab under it would name
    // something no press can reach.
    if let Some(dialog) = &layout.dialog {
        confirm(app, dialog, nodes, x, y);
        return;
    }
    if let Some(open) = &layout.menu {
        if open.device.holds(x, y) {
            let sources = [layout::MENU_LAYOUT, paint::MENU_DRAW];
            menu::inspect(
                nodes,
                &open.device,
                &open.rows,
                crate::locale::text(app.menu_title()),
                x,
                y,
                &sources,
                |_| vec![paint::MENU_DRAW, app::CONTROL_HIT_TEST, app::MENU_ACTION],
            );
            return;
        }
    }
    if layout.strip.holds(x, y) {
        strip(app, layout, nodes, x, y);
        return;
    }
    if let Some(bar) = layout.search {
        if bar.area.holds(x, y) {
            search(app, &bar, nodes, x, y);
            return;
        }
    }
    if let Some(area) = layout.retry {
        if area.holds(x, y) {
            nodes.push_rect(
                crate::locale::text("Retry"),
                "button",
                true,
                area,
                &[
                    paint::RETRY_DRAW,
                    app::CONTROL_HIT_TEST,
                    app::RETRY_START_ACTION,
                ],
            );
            return;
        }
    }
    if let Some(area) = layout.notice {
        if paint::notice_line(app, area).inspect(nodes, x, y, &[paint::NOTICE_DEFINITION]) {
            return;
        }
    }
    if let Some(track) = layout.track {
        if track.holds(x, y) {
            nodes.push_rect(
                crate::locale::text("Scrollback"),
                "scrollbar",
                true,
                track,
                &[
                    paint::SCROLLBAR_DRAW,
                    app::CONTROL_HIT_TEST,
                    app::SCROLLBAR_ACTION,
                ],
            );
            if layout.thumb.holds(x, y) {
                nodes.push_rect(
                    thumb_label(app),
                    "scrollbar-thumb",
                    true,
                    layout.thumb,
                    &[layout::THUMB_LAYOUT, app::SCROLLBAR_ACTION],
                );
            }
            return;
        }
    }
    if layout.grid.holds(x, y) {
        grid(app, layout, nodes, x, y);
    }
}

fn thumb_label(app: &App) -> String {
    let Some(tab) = app.tab() else {
        return crate::locale::text("Scrollback").to_owned();
    };
    let above = tab.screen.first_visible_row();
    let total = tab.screen.total_rows();
    crate::locale::message(
        "Showing line {line} of {total}",
        &[
            ("line", &(regional::integer(above + 1)).to_string()),
            ("total", &(total).to_string()),
        ],
    )
}

fn strip(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let words = Described {
        list: crate::locale::text("Tabs"),
        new_tab: crate::locale::text("New tab"),
        empty: None,
        placed: layout::TAB_LAYOUT,
        select: app::SELECT_TAB_ACTION,
        close: Some(app::CLOSE_TAB_ACTION),
        open: Some(app::NEW_TAB_ACTION),
    };
    layout.tabs.inspect(nodes, &app.strip_tabs(), &words, x, y);
}

fn confirm(app: &App, dialog: &layout::Dialog, nodes: &mut Hierarchy, x: f64, y: f64) {
    let Some(asked) = app.confirm.as_ref() else {
        return;
    };
    seeddesk_app_widgets::dialog::inspect(
        nodes,
        &dialog.device,
        &layout::spec(asked),
        x,
        y,
        &[paint::DIALOG_DRAW, layout::DIALOG_LAYOUT],
        &[
            paint::DIALOG_DRAW,
            app::CONTROL_HIT_TEST,
            app::CONFIRM_CLOSE_ACTION,
        ],
    );
}

/// The shared find bar, which describes itself in logical pixels at the
/// logical point.
fn search(app: &App, bar: &find_bar::Placed, nodes: &mut Hierarchy, x: f64, y: f64) {
    let scale = f64::from(bar.scale.max(1));
    let words = find_bar::Described {
        label: crate::locale::text("Find in the scrollback"),
        placed: layout::SEARCH_LAYOUT,
        action: app::SEARCH_ACTION,
    };
    find_bar::inspect(
        nodes,
        &bar.bar,
        &app.search.bar,
        &words,
        x / scale,
        y / scale,
    );
}

fn grid(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    nodes.push_rect(
        crate::locale::text("Terminal"),
        "terminal",
        true,
        layout.grid,
        &[
            paint::CELL_DRAW,
            app::CONTROL_HIT_TEST,
            app::KEY_ACTION,
            layout::WINDOW_LAYOUT,
        ],
    );
    let Some(tab) = app.tab() else {
        return;
    };
    let (row, column) = layout.cell_at(x, y);
    let Some(line) = tab.screen.visible_line(row) else {
        return;
    };
    let number = tab.screen.number_of(tab.screen.first_visible_row() + row);
    let text = line.text(0, line.columns());
    nodes.push_rect(
        if text.is_empty() {
            crate::locale::message("Line {line}", &[("line", &(number + 1).to_string())])
        } else {
            text
        },
        "line",
        false,
        Rect::new(
            layout.grid.x,
            layout.cell_box(row, 0, 1).y,
            layout.grid.width,
            layout.cell.height,
        ),
        &[paint::CELL_DRAW, screen::CELL_DEFINITION],
    );

    let cell = line.cell(column);
    let (column, width) = if cell.is_wide_tail() && column > 0 {
        (column - 1, 2)
    } else if column + 1 < line.columns() && line.cell(column + 1).is_wide_tail() {
        (column, 2)
    } else {
        (column, 1)
    };
    let cluster = line.visible_cluster(column);
    let character: String = cluster.scalars().collect();
    let label = if cluster.padding() {
        crate::locale::message(
            "Blank cell, line {line} column {column}",
            &[
                ("line", &(number + 1).to_string()),
                ("column", &(column + 1).to_string()),
            ],
        )
    } else {
        if character.len() > 4096 {
            format!(
                "{}\n{character}",
                crate::locale::message(
                    "Character at line {line}, column {column}.",
                    &[
                        ("line", &(number + 1).to_string()),
                        ("column", &(column + 1).to_string())
                    ]
                )
            )
        } else {
            crate::locale::message(
                "{character}  — line {line} column {column}",
                &[
                    ("character", &(character).to_string()),
                    ("line", &(number + 1).to_string()),
                    ("column", &(column + 1).to_string()),
                ],
            )
        }
    };
    nodes.push_rect(
        label,
        "cell",
        false,
        layout.cell_box(row, column, width),
        &[
            paint::CELL_DRAW,
            screen::CELL_DEFINITION,
            app::SELECT_TEXT_ACTION,
        ],
    );
    // The address the cell is part of, if it is part of one. This is what it
    // is whether or not Shift happens to be held, because the report says what
    // stands there rather than what the keyboard is doing this instant.
    if let Some(link) = crate::hyperlink::at(&tab.screen, number, column) {
        let from = if link.start.line == number {
            link.start.column
        } else {
            0
        };
        let to = if link.end.line == number {
            link.end.column.min(layout.columns)
        } else {
            layout.columns
        };
        nodes.push_rect(
            link.address,
            "link",
            true,
            layout.cell_box(row, from, to.saturating_sub(from)),
            &[
                paint::CELL_DRAW,
                crate::hyperlink::LINK_DEFINITION,
                app::OPEN_LINK_ACTION,
            ],
        );
    }
    if let Some(selection) = app.selection.filter(|selection| !selection.is_empty()) {
        if selection.holds(number, column) {
            nodes.push_rect(
                crate::locale::message(
                    "Selected {grain}",
                    &[("grain", paint::grain_name(selection.grain))],
                ),
                "selection",
                false,
                layout.cell_box(row, column, width),
                &[paint::CELL_DRAW, paint::SELECTION_DEFINITION],
            );
        }
    }
}

pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    use seeddesk_app_ui::inventory_probe as probe;
    let layout = layout::compute(app);
    let mut points = Vec::new();
    let window = layout.window;
    probe!(&mut points, window, window, layout.grid);
    for area in layout.tabs.probes() {
        probe!(&mut points, window, area);
    }
    if let Some(track) = layout.track {
        probe!(&mut points, window, track, layout.thumb);
    }
    if let Some(bar) = layout.search {
        probe!(&mut points, window, bar.area);
        for (_, area) in bar.bar.parts() {
            probe!(&mut points, window, bar.device(area));
        }
    }
    if let Some(area) = layout.notice {
        for part in paint::notice_line(app, area).areas() {
            probe!(&mut points, window, part);
        }
    }
    if let Some(area) = layout.retry {
        probe!(&mut points, window, area);
    }
    if let Some(open) = &layout.menu {
        probe!(&mut points, window, open.device.panel);
        for area in &open.device.rows {
            probe!(&mut points, window, *area);
        }
    }
    if let Some(dialog) = &layout.dialog {
        for area in dialog.device.areas() {
            probe!(&mut points, window, area);
        }
    }
    let points = points.into_iter().map(|(x, y)| {
        (
            x / f64::from(app.scale.max(1)),
            y / f64::from(app.scale.max(1)),
        )
    });
    seeddesk_app_ui::inventory::collect(
        seeddesk_app_drawing::widget::build_id(),
        max_nodes,
        points,
        |x, y| payload(app, x, y),
        &["terminal"],
        |node| {
            let mut state = node.interaction();
            if layout.dialog.is_none()
                && layout.inactive.iter().any(|area| {
                    node.is_device_rect(area.x, area.y, area.width, area.height, app.scale.max(1))
                })
            {
                state.enabled(false);
            }
            if node.role == "tab" {
                state.selected = layout.tabs.selected(node);
            }
            if node.role == "text-field" {
                state.focused = Some(app.focused && app.search.bar.has_keys());
            }
            if node.role == "terminal" {
                state.focused = Some(app.focused && !app.search.bar.has_keys());
            }
            state
        },
    )
}

/// Reports appearance/typography and input hold from the live Client after synchronous pane
/// relayouts.
/// Contains no terminal text, title, path, background allocation, or output name, and makes no
/// claim about a submitted/presented frame.
pub fn appearance_inventory(
    app: &App,
    max_nodes: u32,
    appearance: &seeddesk_ui::appearance::Client,
) -> seeddesk_app_ui::inventory::Inventory {
    let mut result = inventory(app, max_nodes);
    let snapshot = appearance.snapshot();
    let preferences = &snapshot.preferences;
    let identity = serde_json::json!({
        "schema": snapshot.schema, "revision": snapshot.revision,
        "accent": preferences.accent, "interface_font": preferences.interface_font,
        "monospace_font": preferences.monospace_font, "text_size": preferences.text_size,
    })
    .to_string();
    for node in &mut result.nodes {
        if node.role == "terminal" {
            node.control_id = Some("seedterm-appearance".into());
            node.value = Some(seeddesk_app_ui::inventory::Value::resource(
                "appearance.typography",
                &identity,
                if appearance.settling() {
                    "settling"
                } else {
                    "settled"
                },
            ));
            node.interaction.enabled(!appearance.settling());
        }
    }
    result
}

#[cfg(test)]
#[path = "appearance_tests.rs"]
mod appearance_tests;

#[cfg(test)]
mod tests {
    use super::payload;
    use crate::app::App;
    use crate::layout;
    use crate::test_support::{click_cell, fill_scrollback, window, write};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{WidgetInspectionPayload as Payload, SCENE_UNITS_PER_PIXEL};

    fn pt(app: &App, x: i32, y: i32) -> (f64, f64) {
        let sc = f64::from(app.scale.max(1));
        (f64::from(x) / sc, f64::from(y) / sc)
    }
    fn cell(app: &App, row: usize, col: usize) -> (f64, f64) {
        let a = layout::compute(app).cell_box(row, col, 1);
        pt(app, a.x + 2, a.y + 2)
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        check_probes(1, p, |x, y| payload(app, x, y))
    }
    fn one(app: &App, p: (f64, f64), sp: &str, w: &str, inter: bool) -> Payload {
        run(app, &[(p, sp, w, inter)]).pop().unwrap()
    }

    #[test]
    fn cells_links_selection_chrome_search_scrollbar_and_scaled_notice_probes() {
        let mut app = window();
        app.resized(800, 500);
        let l = layout::compute(&app);
        let (nt, cl) = (l.tabs.new_tab.unwrap(), l.tabs.slots[0].close.unwrap());
        let g = pt(&app, l.grid.x + 5, l.grid.y + 5);
        let ntp = pt(&app, nt.x + 4, nt.centre_y());
        let clp = pt(&app, cl.x + 2, cl.centre_y());
        let emp = pt(&app, l.window.right() - 2, l.strip.centre_y());
        let ps = [
            (g, "", "", false),
            (ntp, "", "New tab", true),
            (clp, "window/tab-list/tab/button", "", true),
            (emp, "", "", false),
        ];
        let a = run(&app, &ps);
        let n0 = &a[0].nodes;
        assert!(n0.len() >= 3 && n0[0].role == "window" && n0[1].role == "terminal");
        assert!(n0.last().unwrap().role == "cell" && a[3].nodes[0].role == "window");
        assert!(a[3].nodes.len() <= 2);
        assert_nested(&a[0]);

        let mut t = window();
        write(&mut t, "hello");
        let ca = one(&t, cell(&t, 0, 1), "", "e*", false);
        assert!(ca.nodes.last().unwrap().label.contains("column 2"));

        let mut d = window();
        write(&mut d, "e\u{301}f");
        let dc = one(&d, cell(&d, 0, 0), "", "e\u{301}*", false);
        assert!(dc
            .nodes
            .iter()
            .any(|n| n.role == "line" && n.label == "e\u{301}f"));

        let mut ln = window();
        write(&mut ln, "one two three");
        let la = one(&ln, cell(&ln, 0, 5), "window/terminal/line/cell", "", false);
        assert_eq!(la.nodes[2].label, "one two three");
        click_cell(&mut ln, 0, 5, 2);
        let sa = one(&ln, cell(&ln, 0, 5), "", "Selected words", false);
        assert_eq!(sa.nodes.last().unwrap().role, "selection");

        let mut lk = window();
        write(&mut lk, "see https://example.com/a now");
        let ps = [
            (cell(&lk, 0, 8), "", "https://example.com/a", true),
            (cell(&lk, 0, 1), "", "", false),
            (cell(&lk, 0, 26), "", "", false),
        ];
        let la = run(&lk, &ps);
        assert_eq!(la[0].nodes.last().unwrap().role, "link");
        assert!(!roles(&la[1]).contains(&"link") && !roles(&la[2]).contains(&"link"));

        let mut sb = window();
        sb.open_search();
        fill_scrollback(&mut sb, 200, "line\r\n");
        let sl = layout::compute(&sb);
        let bar = sl.search.unwrap();
        let (later, fld) = (bar.device(bar.bar.later), bar.device(bar.bar.query.area));
        let lp = pt(&sb, later.x + 2, later.centre_y());
        let fp = pt(&sb, fld.x + 2, fld.centre_y());
        let tp = pt(&sb, sl.track.unwrap().x + 1, sl.thumb.centre_y());
        let sps = [
            (lp, "", "Later match", false),
            (fp, "", "", true),
            (tp, "window/scrollbar/scrollbar-thumb", "", true),
        ];
        let sa = run(&sb, &sps);
        assert!(sa[0].nodes[1].label == "Find in the scrollback");
        assert_eq!(sa[1].nodes.last().unwrap().role, "text-field");

        let mut sc = window();
        let p0 = pt(&sc, 4, 4);
        let a0 = payload(&sc, p0.0, p0.1).unwrap();
        assert_payload(&a0, p0);
        let r0 = a0.nodes[0].region.spans[0].rectangle;
        sc.rescaled(2);
        sc.resized(1600, 1000);
        let p1 = pt(&sc, 8, 8);
        let a1 = payload(&sc, p1.0, p1.1).unwrap();
        assert_payload(&a1, p1);
        let r1 = a1.nodes[0].region.spans[0].rectangle;
        assert!(r0 == r1 && r0.width == 800 * SCENE_UNITS_PER_PIXEL);
        const ERR: &str = "The clipboard could not be read.";
        sc.report(ERR);
        let msg = crate::paint::notice_line(&sc, layout::compute(&sc).notice.unwrap()).message;
        let na = one(
            &sc,
            pt(&sc, msg.x + 2, msg.centre_y()),
            "window/status-bar/text",
            ERR,
            false,
        );
        assert!(na.nodes[2]
            .sources
            .contains(&crate::paint::NOTICE_DEFINITION));
        let inv = super::inventory(&sc, 128);
        assert_inventory(&inv, |x, y| payload(&sc, x, y));
        let _ = find(&inv, "text", ERR);
    }

    #[test]
    fn inventory_opacity_tabs_search_focus_and_close_dialog_roundtrip() {
        let mut app = window();
        app.tab_mut()
            .unwrap()
            .screen
            .feed(b"INVENTORY_PRIVATE_TERMINAL_TEXT");
        let i0 = super::inventory(&app, 128);
        assert!(i0.nodes_complete);
        assert_inventory(&i0, |x, y| payload(&app, x, y));
        for r in ["button", "tab", "terminal"] {
            let _ = find(&i0, r, "");
        }
        let no_lc = i0
            .nodes
            .iter()
            .all(|n| !matches!(n.role.as_str(), "line" | "cell"));
        let raw = serde_json::to_string(&i0).unwrap();
        assert!(no_lc && !raw.contains("INVENTORY_PRIVATE_TERMINAL_TEXT"));

        app.open_detached_tab();
        app.select_tab(1);
        let i1 = super::inventory(&app, 128);
        let tabs: Vec<_> = i1.nodes.iter().filter(|n| n.role == "tab").collect();
        let sel = tabs
            .iter()
            .filter(|n| n.interaction.selected == Some(true))
            .count();
        assert!(tabs.len() == 2 && sel == 1);

        app.focused = true;
        app.open_search();
        let i2 = super::inventory(&app, 128);
        assert_eq!(find(&i2, "text-field", "").interaction.focused, Some(true));
        assert_eq!(find(&i2, "terminal", "").interaction.focused, Some(false));

        let mut ca = window();
        ca.tabs[0].pretend_running = Some("bash".into());
        ca.request_close_window();
        assert!(!ca.exit);
        let ci = super::inventory(&ca, 128);
        let dlg = ci
            .nodes
            .iter()
            .position(|n| n.role == "dialog" && n.label == "Close SeedTerm?");
        let dlg = dlg.unwrap();
        let child = |r, l| {
            ci.nodes
                .iter()
                .find(|n| n.role == r && n.label == l && n.parent == Some(dlg))
        };
        const RUN: &str = "bash is still running, and closing SeedTerm ends it.";
        assert!(child("text", RUN).is_some() && child("button", "Keep it open").is_some());
        let (x, y) = node_center(child("button", "Close it").unwrap());
        ca.pointer_moved(x, y);
        ca.press(1);
        ca.release();
        assert!(ca.exit);
    }

    #[test]
    fn out_of_bounds_and_full_window_grid_contract() {
        let mut app = window();
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));
        assert!(payload(&app, 10_000.0, 10_000.0).is_none());
        app.open_search();
        write(&mut app, "one two three\r\n");
        fill_scrollback(&mut app, 200, "scrollback\r\n");
        app.open_detached_tab();
        app.report("Something to look at");
        let mut asked = 0;
        assert_grid((app.width, app.height), (9, 5), 0, false, |x, y| {
            let a = payload(&app, x, y)?;
            assert_app_sources(&a, pf!("src/"), true);
            assert!(serde_json::to_string(&a).is_ok());
            asked += 1;
            Some(a)
        });
        assert!(asked > 100, "only {asked} points");
    }
}
