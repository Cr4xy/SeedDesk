//! Builds Point-at answers from super::layout to match paint and input. Never stamp WidgetSource
//! locations here; reference consts at the real sites (e.g. super::paint::NETWORK_ROW_DRAW,
//! super::app::NETWORK_ACTION).

use crate::service_locale as loc;
use seeddesk_app_drawing::widget::WidgetNode;
use seeddesk_app_widgets::chart::{self, series, Part};
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::split_pane;
use seeddesk_app_widgets::switch;

use super::app::{self, App, Focus, Target};
use super::geom::Rect;
use super::layout::{self, Detail, Graph, Layout, Networks, Sheet, Sidebar, Toolbar};
use super::widget::{
    Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryPayload,
};
use super::{configuration_ui, format, paint, sheets, ui};

#[must_use]
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let layout = layout::compute(app);
    if !layout.window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        loc::text("Network page"),
        "page",
        false,
        layout.window,
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );
    if app.configuration_open() {
        configuration_ui::inspect(app, &mut nodes, x, y);
        return nodes.finish(x, y);
    }
    if let Some(editor) = &app.enterprise {
        editor.inspect(&mut nodes, &app.text, layout.window, x, y);
        return nodes.finish(x, y);
    }
    if let Some(sheet) = &layout.sheet {
        if sheet.area().holds(x, y) {
            self::sheet(app, sheet, &mut nodes, x, y);
        } else {
            // Everything behind the sheet really is drawn over, and nothing
            // behind it can be pressed, so that is what is reported for it.
            nodes.push_rect(
                loc::text("The window, dimmed while a passphrase is asked for"),
                "group",
                false,
                layout.window,
                &[paint::SHEET_DRAW],
            );
        }
        return nodes.finish(x, y);
    }
    if let Some(panel) = &layout.panel {
        sheets::inspect(app, panel, &mut nodes, x, y);
        return nodes.finish(x, y);
    }
    let divider = split_pane::Described {
        first: "the devices",
        second: "the device's details",
        placed: layout::SIDEBAR_SPLIT,
    };
    if layout.split.inspect(&mut nodes, divider, x, y) {
        return nodes.finish(x, y);
    }
    if layout.toolbar.area.holds(x, y) {
        toolbar(app, &layout.toolbar, &mut nodes, x, y);
    } else if layout.sidebar.area.holds(x, y) {
        sidebar(&layout.sidebar, &mut nodes, x, y);
    } else if layout.detail.area.holds(x, y) {
        detail(app, &layout.detail, &mut nodes, x, y);
    } else {
        paint::status(app, layout.status).inspect(
            &mut nodes,
            x,
            y,
            &[layout::DEFINITION, app::STATUS_DEFINITION],
        );
    }
    nodes.finish(x, y)
}

fn toolbar(app: &App, toolbar: &Toolbar, nodes: &mut Hierarchy, x: f64, y: f64) {
    let mut hit = ui::Hit::new(nodes, x, y);
    hit.push(
        loc::text("Networking switches"),
        "tool-bar",
        false,
        toolbar.area,
        &[layout::DEFINITION, paint::TOOLBAR_DRAW],
    );
    let sw_src = &[
        switch::DRAW,
        app::HIT_TEST,
        app::SWITCH_ACTION,
        layout::DEFINITION,
    ];
    for (sw, target) in [
        (Some(&toolbar.networking), Target::Networking),
        (toolbar.wireless.as_ref(), Target::Wireless),
    ] {
        if let Some(sw) = sw {
            if hit.node(
                sw.area,
                sw.caption,
                switch::ROLE,
                app.enabled(target),
                sw_src,
            ) {
                return;
            }
        }
    }
    if hit.button(
        toolbar.refresh,
        loc::text("Refresh"),
        true,
        &[paint::BUTTON_DRAW, app::HIT_TEST, app::SWITCH_ACTION],
    ) || hit.button(
        toolbar.radios,
        loc::text("Airplane mode…"),
        app.enabled(Target::Open(sheets::Kind::Radios)),
        &[paint::BUTTON_DRAW, app::HIT_TEST, sheets::ACTION],
    ) {
        return;
    }
    if hit.holds(toolbar.configure) {
        let label = app.configuration.catalog().text(configuration_ui::TITLE);
        hit.push(
            label,
            "button",
            true,
            toolbar.configure,
            &[paint::BUTTON_DRAW, app::HIT_TEST, configuration_ui::SOURCE],
        );
        return;
    }
    if hit.holds(toolbar.reach) {
        let label = loc::format("Connectivity: {value}", &[("value", &toolbar.reach_text)]);
        let on = app.enabled(Target::Open(sheets::Kind::Connectivity));
        hit.push(
            label,
            "button",
            on,
            toolbar.reach,
            &[paint::TOOLBAR_DRAW, app::HIT_TEST, sheets::ACTION],
        );
    }
}

fn sidebar(sidebar: &Sidebar, nodes: &mut Hierarchy, x: f64, y: f64) {
    let mut hit = ui::Hit::new(nodes, x, y);
    hit.push(
        loc::text("The machine's network devices"),
        "list",
        false,
        sidebar.area,
        &[layout::DEFINITION, paint::SIDEBAR_DRAW],
    );
    if hit.text(
        sidebar.heading,
        loc::text("Devices"),
        &[paint::SIDEBAR_DRAW],
    ) {
        return;
    }
    if sidebar.bar.is_shown()
        && hit.node(
            sidebar.bar.track,
            loc::text("How far down the devices this list is"),
            "scrollbar",
            true,
            &[paint::SCROLLBAR_DRAW, app::HIT_TEST],
        )
    {
        return;
    }
    let row_src = &[
        paint::DEVICE_ROW_DRAW,
        app::HIT_TEST,
        app::SELECT_ACTION,
        layout::DEFINITION,
    ];
    for row in &sidebar.rows {
        let area = row.area.intersect(sidebar.viewport);
        if hit.holds(area) {
            let label = format!("{} · {}", row.title_text, row.detail_text);
            hit.push(label, "list-item", true, area, row_src);
            return;
        }
    }
    if sidebar.rows.is_empty() {
        hit.text(
            sidebar.empty,
            loc::text("No network devices"),
            &[paint::SIDEBAR_DRAW],
        );
    }
}

fn detail(app: &App, detail: &Detail, nodes: &mut Hierarchy, x: f64, y: f64) {
    let mut hit = ui::Hit::new(nodes, x, y);
    if app.selected_device().is_none() {
        hit.push(
            loc::text("This machine has no network device to show"),
            "text",
            false,
            detail.empty,
            &[paint::DETAIL_EMPTY_DRAW],
        );
        return;
    }
    hit.push(
        detail.heading_text.as_str(),
        "group",
        false,
        detail.area,
        &[layout::DEFINITION],
    );
    if hit.node(
        detail.heading,
        detail.heading_text.as_str(),
        "heading",
        false,
        &[paint::HEADING_DRAW],
    ) || hit.text(
        detail.subtitle,
        detail.subtitle_text.as_str(),
        &[paint::HEADING_DRAW],
    ) {
        return;
    }
    let btn_src = &[
        paint::BUTTON_DRAW,
        app::HIT_TEST,
        app::DEVICE_ACTION,
        layout::DEFINITION,
    ];
    for btn in &detail.actions {
        if hit.button(btn.area, btn.label, btn.enabled, btn_src) {
            return;
        }
    }
    if hit.holds(detail.facts_panel) {
        hit.push(
            loc::text("What this device is and what it holds"),
            "group",
            false,
            detail.facts_panel,
            &[layout::DEFINITION],
        );
        for fact in &detail.facts {
            if hit.holds(fact.area) {
                let label = loc::format(
                    "{value}: {value2}",
                    &[("value", fact.name), ("value2", &fact.value)],
                );
                hit.push(
                    label,
                    "text",
                    false,
                    fact.area,
                    &[paint::FACTS_DRAW, layout::FACTS_DEFINITION],
                );
                return;
            }
        }
        return;
    }
    if let Some(graph) = detail.graph.as_ref().filter(|g| hit.holds(g.area)) {
        self::graph(graph, hit.nodes, x, y);
        return;
    }
    if let Some(networks) = detail.networks.as_ref().filter(|n| hit.holds(n.area)) {
        self::networks(app, networks, hit.nodes, x, y);
    }
}

fn graph(graph: &Graph, nodes: &mut Hierarchy, x: f64, y: f64) {
    let chart = &graph.chart;
    match chart.inspect(nodes, x, y, &graph.label(), false, &[layout::DEFINITION]) {
        Some(Part::Legend) => {
            graph
                .legend
                .inspect(nodes, x, y, &graph.names(), &[layout::DEFINITION]);
        }
        Some(Part::Plot) if graph.is_empty() => {
            nodes.push_rect(
                loc::text(layout::GRAPH_EMPTY),
                "text",
                false,
                chart.plot,
                &[chart::DRAW, layout::DEFINITION],
            );
        }
        Some(Part::Plot) => {
            series::inspect_with(
                chart,
                nodes,
                (x, y),
                &graph.series(),
                layout::GRAPH_REGIONS,
                &[layout::DEFINITION],
                &|_, rate| Some(format::rate(rate)),
            );
        }
        _ => {}
    }
}

fn networks(app: &App, networks: &Networks, nodes: &mut Hierarchy, x: f64, y: f64) {
    let mut hit = ui::Hit::new(nodes, x, y);
    hit.push(
        networks.heading_text.as_str(),
        "list",
        false,
        networks.area,
        &[layout::DEFINITION, paint::NETWORKS_DRAW],
    );
    if hit.text(
        networks.heading,
        networks.heading_text.as_str(),
        &[paint::NETWORKS_DRAW],
    ) {
        return;
    }
    if networks.bar.is_shown()
        && hit.node(
            networks.bar.track,
            loc::text("How far down the networks this list is"),
            "scrollbar",
            true,
            &[paint::SCROLLBAR_DRAW, app::HIT_TEST],
        )
    {
        return;
    }
    let btn_src = &[paint::NETWORK_ROW_DRAW, app::HIT_TEST, app::NETWORK_ACTION];
    let row_src = &[
        paint::NETWORK_ROW_DRAW,
        app::HIT_TEST,
        app::NETWORK_ACTION,
        layout::DEFINITION,
    ];
    for row in &networks.rows {
        for (area, tmpl) in [(row.edit, "Edit {value}"), (row.forget, "Forget {value}")] {
            if let Some(area) = area.filter(|&a| hit.holds(a)) {
                let label = loc::format(tmpl, &[("value", &row.name_text)]);
                hit.push(label, "button", true, area, btn_src);
                return;
            }
        }
        if !hit.holds(row.area) {
            continue;
        }
        let label = format!("{} · {}", row.name_text, row.detail_text);
        hit.push(
            label,
            "list-item",
            app.enabled(Target::Network(row.index)),
            row.area,
            row_src,
        );
        if hit.holds(row.bars) {
            hit.push(
                signal_label(app, row.index),
                "meter",
                false,
                row.bars,
                &[paint::BARS_DRAW],
            );
        } else if let Some(lock) = row.lock.filter(|&l| hit.holds(l)) {
            hit.push(
                loc::text("This network wants something typed"),
                "marker",
                false,
                lock,
                &[paint::LOCK_DRAW],
            );
        }
        return;
    }
    if networks.rows.is_empty() {
        hit.text(networks.empty, networks.empty_text, &[paint::NETWORKS_DRAW]);
    }
}

fn signal_label(app: &App, index: usize) -> String {
    app.selected_device()
        .and_then(|d| d.networks.get(index))
        .map_or_else(
            || loc::text("Signal").to_owned(),
            |n| {
                loc::format(
                    "Signal {value}% · {value2}",
                    &[
                        ("value", &n.strength.to_string()),
                        ("value2", format::strength(n.strength)),
                    ],
                )
            },
        )
}

fn sheet(app: &App, sheet: &Sheet, nodes: &mut Hierarchy, x: f64, y: f64) {
    let mut answers = layout::sheet_answers(app.enabled(Target::SheetJoin));
    if sheet.pending {
        answers[1] = dialog::Button::primary(loc::text("Joining…")).enabled(false);
    }
    if dialog::inspect(
        nodes,
        &sheet.frame,
        &layout::sheet_spec(sheet, &answers),
        x,
        y,
        &[layout::DEFINITION, paint::SHEET_DRAW],
        &[paint::BUTTON_DRAW, app::HIT_TEST, app::SHEET_ACTION],
    ) {
        return;
    }
    let mut hit = ui::Hit::new(nodes, x, y);
    let _ = hit.node(
        sheet.field,
        loc::text("Passphrase"),
        "text-field",
        app.enabled(Target::SheetField),
        &[paint::FIELD_DRAW, app::HIT_TEST, app::TYPING],
    ) || hit.text(
        sheet.status,
        sheet.status_text.as_str(),
        &[paint::SHEET_DRAW],
    ) || hit.button(
        sheet.show,
        sheet.show_label,
        true,
        &[paint::BUTTON_DRAW, app::HIT_TEST, app::SHEET_ACTION],
    );
}

/// Enumerates UI by probing box centers through payload(), ensuring inventory cannot invent a role,
/// label, region, or source location that point inspection would not return.
#[must_use]
pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    if app.configuration_open() {
        return configuration_ui::inventory(app, max_nodes);
    }
    let layout = layout::compute(app);
    let mut probes = Vec::new();
    let mut probe = |area: Rect| {
        if !area.is_empty() {
            probes.push((
                f64::from(area.x + area.width / 2),
                f64::from(area.centre_y()),
                (),
            ));
        }
    };
    probe(layout.window);
    paint::status(app, layout.status)
        .areas()
        .for_each(&mut probe);
    if let Some(editor) = &app.enterprise {
        let panel = editor.layout(&app.text, layout.window);
        panel.frame.areas().for_each(&mut probe);
        for row in panel.rows {
            probe(row.caption);
            probe(row.area);
        }
    } else if let Some(sheet) = &layout.sheet {
        sheet.frame.areas().for_each(&mut probe);
        [sheet.field, sheet.show, sheet.status]
            .into_iter()
            .for_each(&mut probe);
    } else if let Some(panel) = &layout.panel {
        sheets::areas(panel).into_iter().for_each(&mut probe);
    } else {
        let tb = &layout.toolbar;
        let sb = &layout.sidebar;
        let dt = &layout.detail;
        [
            tb.area,
            tb.networking.area,
            tb.wireless.as_ref().map_or(Rect::EMPTY, |w| w.area),
            tb.reach,
            tb.radios,
            tb.refresh,
            tb.configure,
            layout.split.grip,
            sb.area,
            sb.heading,
            sb.bar.track,
        ]
        .into_iter()
        .for_each(&mut probe);
        for row in &sb.rows {
            probe(row.area.intersect(sb.viewport));
        }
        [dt.area, dt.heading, dt.subtitle, dt.empty]
            .into_iter()
            .for_each(&mut probe);
        for btn in &dt.actions {
            probe(btn.area);
        }
        probe(dt.facts_panel);
        for fact in &dt.facts {
            probe(fact.area);
        }
        if let Some(g) = &dt.graph {
            [g.area, g.chart.plot].into_iter().for_each(&mut probe);
            g.legend.entries.iter().for_each(|e| probe(e.area));
        }
        if let Some(nets) = &dt.networks {
            [nets.area, nets.heading, nets.bar.track, nets.empty]
                .into_iter()
                .for_each(&mut probe);
            for r in &nets.rows {
                [r.area, r.bars]
                    .into_iter()
                    .chain(r.lock)
                    .chain(r.edit)
                    .chain(r.forget)
                    .for_each(&mut probe);
            }
        }
    }
    ui::collect_inventory(
        probes,
        max_nodes,
        |x, y| payload(app, x, y),
        |_, _, node, pt, _| (None, None, interaction_of(app, &layout, node, pt)),
    )
}

fn interaction_of(
    app: &App,
    layout: &Layout,
    node: &WidgetNode,
    point: (f64, f64),
) -> WidgetInteractionState {
    if node.role == split_pane::ROLE {
        return split_pane::interaction(app.sidebar_split.has_keys()).into();
    }
    if node.role == switch::ROLE {
        if let Some(on) = switch_position(layout, &node.label) {
            return switch::interaction(on, node.interactive, None);
        }
    }
    let interactive = matches!(
        node.role,
        "button" | "list-item" | "text-field" | "scrollbar"
    );
    let enabled = interactive
        && node.interactive
        && (layout.sheet.is_some()
            || app.enterprise.is_some()
            || layout.panel.is_some()
            || !layout.inactive.iter().any(|r| r.holds(point.0, point.1)));
    WidgetInteractionState {
        interactive,
        enabled,
        supports_press: interactive && enabled && node.role != "scrollbar",
        focused: (node.role == "text-field").then(|| {
            if let Some(panel) = &layout.panel {
                panel
                    .fields
                    .iter()
                    .find(|(_, _, area, _)| area.holds(point.0, point.1))
                    .is_some_and(|(i, ..)| panel.focused == Some(sheets::Control::Field(*i)))
            } else if let Some(editor) = app.enterprise.as_ref().filter(|e| !e.asking()) {
                editor
                    .layout(&app.text, layout.window)
                    .rows
                    .iter()
                    .find(|r| r.area.holds(point.0, point.1))
                    .is_some_and(|r| editor.focused == Some(r.control))
            } else {
                app.focus == Focus::Passphrase
            }
        }),
        checked: None,
        selected: selected_position(app, layout, node),
        expanded: None,
    }
}

fn switch_position(layout: &Layout, label: &str) -> Option<bool> {
    [
        Some(&layout.toolbar.networking),
        layout.toolbar.wireless.as_ref(),
    ]
    .into_iter()
    .flatten()
    .find(|s| s.caption == label)
    .map(|s| s.on)
}

fn selected_position(app: &App, layout: &Layout, node: &WidgetNode) -> Option<bool> {
    if node.role != "list-item" {
        return None;
    }
    let matches_rect = |r| node.region == seeddesk_app_drawing::widget::WidgetRegion::logical(r);
    if node.sources.contains(&app::SELECT_ACTION) {
        return layout
            .sidebar
            .rows
            .iter()
            .find(|r| matches_rect(r.area))
            .map(|r| r.index == app.selected_index());
    }
    if node.sources.contains(&app::NETWORK_ACTION) {
        return layout
            .detail
            .networks
            .as_ref()
            .and_then(|n| n.rows.iter().find(|r| matches_rect(r.area)))
            .map(|r| r.joined);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{inventory, payload};
    use crate::pages::network::app::{App, Target};
    use crate::pages::network::fixture::{self, window};
    use crate::pages::network::widget::{
        build_id, WidgetInventoryNode as WNode, WidgetInventoryPayload as WInv, MAX_INVENTORY_NODES,
    };
    use crate::pages::network::{layout, theme};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{SceneRect, WidgetInspectionPayload as Payload};
    use seeddesk_app_widgets::chart::{self, legend, series};
    use seeddesk_app_widgets::split_pane;
    use seeddesk_settings_ui::test_support::inspect::assert_bounded_inventory_truncates;
    use seeddesk_settings_ui::test_support::rect_centre as rc;

    fn full(app: &App) -> WInv {
        inventory(app, u32::try_from(MAX_INVENTORY_NODES).unwrap())
    }
    fn chk_src(a: &Payload) {
        assert_app_sources(a, pf!("src/pages/network/"), true);
        let mut srcs = a.nodes.iter().flat_map(|n| &n.sources);
        assert!(srcs.all(|s| !s.path().ends_with("/inspect.rs")));
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        let out = check_probes(1, p, |x, y| payload(app, x, y));
        out.iter().for_each(chk_src);
        out
    }
    fn wmatch(got: &str, want: &str) -> bool {
        want.is_empty()
            || want
                .strip_prefix('*')
                .and_then(|s| s.strip_suffix('*'))
                .map_or_else(
                    || {
                        want.strip_suffix('*')
                            .map_or_else(|| got == want, |p| got.starts_with(p))
                    },
                    |sub| got.contains(sub),
                )
    }
    fn wfind<'a>(i: &'a WInv, r: &str, l: &str) -> &'a WNode {
        let m = |n: &&WNode| (r.is_empty() || n.role == r) && wmatch(&n.label, l);
        i.nodes
            .iter()
            .find(m)
            .unwrap_or_else(|| panic!("no ({r:?}, {l:?})"))
    }
    fn assert_winv(i: &WInv) {
        assert!(i.nodes_complete && i.nodes_total == Some(i.nodes.len()));
        assert_eq!(i.build_id, build_id());
        for (idx, n) in i.nodes.iter().enumerate() {
            assert!(n.parent.is_none_or(|p| p < idx) && !n.label.is_empty());
            assert!(!n.sources.is_empty() && !n.region.spans.is_empty());
        }
    }
    fn lpt(r: crate::pages::network::geom::Rect) -> (f64, f64) {
        (f64::from(r.x + 2), f64::from(r.centre_y()))
    }

    #[test]
    fn chrome_controls_status_graph_wire_schema_and_empty_states() {
        let mut app = window();
        let l = layout::compute(&app);
        let row1 = &l.detail.networks.as_ref().unwrap().rows[1];
        let fact = l
            .detail
            .facts
            .iter()
            .find(|f| f.name == "IPv4 address")
            .unwrap();
        let st_msg = crate::pages::network::paint::status(&app, l.status).message;
        let sum = app.status().text;
        assert!(sum.contains("wlp2s0"));
        let g0 = l.detail.graph.as_ref().unwrap();
        let div_r = format!("page/{}", split_pane::ROLE);
        const DIV: &str = "Divider between the devices and the device's details";
        let ps = [
            (rc(l.toolbar.refresh), "", "Refresh", true),
            (rc(l.toolbar.networking.area), "", "Networking", true),
            (rc(l.toolbar.networking.track), "", "", true),
            (rc(row1.area), "", "", true),
            (rc(row1.bars), "", "*71%*", false),
            (rc(fact.area), "", "IPv4 address: 192.168.1.24/24", false),
            (lpt(st_msg), "page/status-bar/text", &sum, false),
            (rc(l.split.grip), &div_r, DIV, true),
            (rc(g0.chart.plot), "", layout::GRAPH_EMPTY, false),
        ];
        let a = run(&app, &ps);
        let n0 = &a[0].nodes;
        assert!(n0[0].role == "page" && !n0[0].interactive && n0.last().unwrap().role == "button");
        let sr = SceneRect::from_logical(l.toolbar.refresh);
        assert_wire_schema(&a[0], n0.len() - 1, sr, 256 * 1024);
        assert_eq!(n0.last().unwrap().region.spans.len(), 1);
        let sw = a[1].nodes.last().unwrap();
        let files: Vec<_> = sw.sources.iter().map(|s| s.path()).collect();
        const SW_FILE: &str = "crates/apps/seeddesk-app-widgets/src/switch.rs";
        assert_eq!(sw.role, "switch");
        let want = [
            SW_FILE,
            pf!("src/pages/network/app.rs"),
            pf!("src/pages/network/layout.rs"),
        ];
        assert!(want.iter().all(|w| files.iter().any(|f| f == w)));
        let enc = serde_json::to_string(&a[2]).unwrap();
        let needles = [
            "\"build_id\"",
            "\"nodes\"",
            "\"interactive\":true",
            "\"purpose\":\"draw\"",
            "\"purpose\":\"hit_test\"",
            "\"purpose\":\"action\"",
            pf!("src/pages/network/"),
        ];
        assert!(needles.iter().all(|n| enc.contains(n)));
        assert!(a[3].nodes.iter().any(|n| n.label.starts_with("Neighbour")));
        assert_eq!(a[4].nodes.last().unwrap().role, "meter");
        assert_eq!(a[8].nodes.last().unwrap().role, "text");
        assert_eq!(labels(&a[6]), ["Network page", "Status bar", sum.as_str()]);

        let i = full(&app);
        let _ = wfind(&i, "text", &sum);
        let div = wfind(&i, split_pane::ROLE, "").interaction;
        assert!(div.interactive && !div.supports_press && div.focused == Some(false));

        let refusal = "Could not join that network: it went away";
        app.refused(refusal);
        let rm = crate::pages::network::paint::status(&app, l.status).message;
        run(&app, &[(lpt(rm), "page/status-bar/text", refusal, false)]);
        let _ = wfind(&full(&app), "text", refusal);

        let car = fixture::carrying();
        let g = layout::compute(&car).detail.graph.unwrap();
        let ch = &g.chart;
        let (gx, gy) = (ch.x.place(0.5), ch.y.place(g.ceiling / 2.0));
        let q = series::bar_height(ch, 1_000.0, ch.plot.height, 1);
        let out_pt = (gx, f64::from(ch.plot.bottom() - q) + 0.5);
        let gps = [
            ((gx, gy), "", g.received_text.as_str(), false),
            (out_pt, "", g.sent_text.as_str(), false),
            (
                rc(g.legend.entries[1].area),
                "",
                g.sent_text.as_str(),
                false,
            ),
        ];
        let ga = run(&car, &gps);
        let r = roles(&ga[0]);
        assert_eq!(
            r[r.len() - 3..],
            [chart::ROLE, chart::PLOT_ROLE, series::ROLE]
        );
        let whole = &ga[0].nodes[r.len() - 3];
        assert!(whole.label == g.label() && whole.label.starts_with("In "));
        assert!(whole.label.contains(" · Out ") && whole.sources.contains(&chart::DRAW));
        assert!(whole.sources.contains(&layout::DEFINITION));
        let bars = ga[0].nodes.last().unwrap();
        assert!(bars.sources.contains(&series::DRAW) && bars.region.spans.len() > 1);
        assert_eq!(ga[2].nodes.last().unwrap().role, legend::ENTRY_ROLE);

        let mut empty = App::for_test();
        empty.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let ep = rc(layout::compute(&empty).detail.empty);
        run(
            &empty,
            &[(ep, "", "This machine has no network device to show", false)],
        );
        assert!(!full(&empty).nodes.is_empty());
    }

    #[test]
    fn sheet_masking_inventory_truncation_and_ambiguous_row_selection() {
        let mut app = window();
        let taken = full(&app);
        assert!(taken.nodes.len() > 12);
        assert_winv(&taken);
        let sw = wfind(&taken, "switch", "Networking").interaction;
        assert!(sw.interactive && sw.supports_press && sw.checked == Some(true));
        let kit = wfind(&taken, "list-item", "Kitchen ·*").interaction;
        assert_eq!(kit.selected, Some(true));
        let pg = wfind(&taken, "page", "").interaction;
        assert!(!pg.interactive && !pg.supports_press);
        assert_bounded_inventory_truncates(&taken, &inventory(&app, 4), 4);

        let l0 = layout::compute(&app);
        app.activate(Target::Network(1));
        let l1 = layout::compute(&app);
        let sps = [
            (rc(l1.sheet.as_ref().unwrap().field), "", "Passphrase", true),
            (rc(l1.toolbar.refresh), "page/group", "*dimmed*", false),
            (rc(l0.split.grip), "page/group", "", false),
        ];
        let sa = run(&app, &sps);
        assert!(sa[0].nodes.last().unwrap().role == "text-field");
        assert!(sa[1].nodes.iter().all(|n| !n.interactive));
        let si = full(&app);
        let _ = wfind(&si, "dialog", "Join Neighbour");
        assert!(wfind(&si, "text-field", "").interaction.focused == Some(true));
        assert!(!wfind(&si, "button", "Join").interaction.enabled);

        let mut dup = window();
        let mut mach = fixture::described();
        let mut clone = mach.devices[0].clone();
        clone.path = "/duplicate-device".into();
        mach.devices.push(clone);
        dup.describe(mach, 0);
        dup.select(dup.machine.devices.len() - 1);
        let pl = layout::compute(&dup);
        let (first, sel) = (&pl.sidebar.rows[0], pl.sidebar.rows.last().unwrap());
        assert_eq!(first.title_text, sel.title_text);
        for r in [first, sel] {
            let a = run(&dup, &[(rc(r.area), "", "", true)]);
            let n = a[0].nodes.iter().find(|n| n.role == "list-item").unwrap();
            let got = super::selected_position(&dup, &pl, n);
            assert_eq!(got, Some(r.index == dup.selected_index()));
        }
        let (title, idx) = (sel.title_text.clone(), dup.selected_index());
        dup.machine.devices[idx].networks[2].name = format!("{title} Cafe");
        let pl = layout::compute(&dup);
        let net = &pl.detail.networks.as_ref().unwrap().rows[2];
        let a = run(&dup, &[(rc(net.area), "", "", true)]);
        let mut n = a[0]
            .nodes
            .iter()
            .find(|n| n.role == "list-item")
            .unwrap()
            .clone();
        assert_eq!(super::selected_position(&dup, &pl, &n), Some(false));
        n.sources.clear();
        assert_eq!(super::selected_position(&dup, &pl, &n), None);
    }

    #[test]
    fn enterprise_inventory_tracks_focused_editor_field() {
        use crate::pages::network::enterprise_ui::Control;
        let mut app = fixture::enterprise_window();
        app.activate(Target::Enterprise(Control::Method));
        let check = |a: &App, foc: Option<Control>| {
            let ent = a.enterprise.as_ref().unwrap();
            let panel = ent.layout(&a.text, layout::compute(a).window);
            let taken = full(a);
            let mut n_f = 0;
            for r in panel.rows.iter().filter(|r| r.control.field().is_some()) {
                let (x, y) = rc(r.area);
                let hit = |n: &&WNode| n.role == "text-field" && n.region.contains(x, y);
                let f = taken.nodes.iter().find(hit).unwrap();
                assert_eq!(
                    f.interaction.focused,
                    Some(foc == Some(r.control)),
                    "{}",
                    r.label
                );
                n_f += 1;
            }
            let mut others = taken.nodes.iter().filter(|n| n.role != "text-field");
            assert!(n_f > 0 && others.all(|n| n.interaction.focused.is_none()));
        };
        check(&app, None);
        for c in [Control::Identity, Control::Anonymous] {
            app.activate(Target::Enterprise(c));
            check(&app, Some(c));
        }
        for c in [Control::Domain, Control::Password] {
            app.activate(Target::Enterprise(Control::Next));
            check(&app, None);
            app.activate(Target::Enterprise(c));
            check(&app, Some(c));
        }
    }

    #[test]
    fn out_of_bounds_and_grid_sweep_sources() {
        let mut app = window();
        let (w, h) = (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        assert_oob(w, h, |x, y| payload(&app, x, y));
        app.activate(Target::Network(1));
        let mut seen = 0;
        assert_grid(app.size(), (11, 7), 0, false, |x, y| {
            let a = payload(&app, x, y)?;
            chk_src(&a);
            seen += 1;
            Some(a)
        });
        assert!(seen > 100, "only {seen} answers");
    }
}
