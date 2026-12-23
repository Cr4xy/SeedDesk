//! **Point at...** hit-testing and bounded widget inventory built directly from
//! `crate::keyboard::layout` boxes so reports match painted/clickable geometry.
//! Never stamps source locations here; locations come from `const`s co-located with the real
//! draw/action code (e.g. `CATALOGUE_DRAW`, `CATALOGUE_ACTION`).

use crate::localization::text as t;
use std::collections::BTreeMap;

use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::split_pane;

use crate::keyboard::app::{self, App};
use crate::keyboard::geom::Rect;
use crate::keyboard::layout::{self, Layout};
use crate::keyboard::paint;
use crate::keyboard::shortcuts;
use crate::keyboard::widget::{
    build_id, Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryNode,
    WidgetInventoryPayload, WidgetSource, MAX_INVENTORY_NODES,
};

pub(super) struct Hit<'a> {
    pub nodes: &'a mut Hierarchy,
    pub x: f64,
    pub y: f64,
}

impl Hit<'_> {
    pub(super) fn group(
        &mut self,
        area: Rect,
        role: &'static str,
        label: impl Into<String>,
        src: &[WidgetSource],
    ) {
        self.nodes.push_rect(label, role, false, area, src);
    }

    pub(super) fn leaf<S: Into<String>>(
        &mut self,
        area: Rect,
        role: &'static str,
        interactive: bool,
        src: &[WidgetSource],
        label: impl FnOnce() -> S,
    ) -> bool {
        if area.holds(self.x, self.y) {
            self.nodes.push_rect(label(), role, interactive, area, src);
            return true;
        }
        false
    }

    pub(super) fn text<S: Into<String>>(
        &mut self,
        area: Rect,
        src: &[WidgetSource],
        label: impl FnOnce() -> S,
    ) -> bool {
        self.leaf(area, "text", false, src, label)
    }

    pub(super) fn label<S: Into<String>>(
        &mut self,
        area: Rect,
        src: &[WidgetSource],
        label: impl FnOnce() -> S,
    ) -> bool {
        self.leaf(area, "label", false, src, label)
    }

    pub(super) fn button<S: Into<String>>(
        &mut self,
        area: Rect,
        enabled: bool,
        src: &[WidgetSource],
        label: impl FnOnce() -> S,
    ) -> bool {
        self.leaf(area, "button", enabled, src, label)
    }
}

#[must_use]
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let layout = layout::compute(app);
    payload_with(app, &layout, None, x, y)
}

fn payload_with(
    app: &App,
    layout: &Layout,
    shortcuts_layout: Option<&shortcuts::Layout>,
    x: f64,
    y: f64,
) -> Option<WidgetInspectionPayload> {
    if !layout.window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    let mut hit = Hit {
        nodes: &mut nodes,
        x,
        y,
    };
    hit.group(
        layout.window,
        "page",
        t("Keyboard page"),
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );

    let divider = split_pane::Described {
        first: t("the layouts in use"),
        second: t("every layout this machine has"),
        placed: layout::COLUMN_SPLIT,
    };
    if let Some(editor) = app.shortcuts.editor.as_ref().filter(|_| app.shortcuts.open) {
        crate::keyboard::command_editor::inspect(app, editor, hit.nodes, x, y);
    } else if app.shortcuts.open {
        match shortcuts_layout {
            Some(l) => shortcuts::inspect_with(app, l, &mut hit),
            None => shortcuts::inspect_with(app, &shortcuts::layout(app), &mut hit),
        }
    } else if app.characters.is_open() && layout.body.holds(x, y) {
        crate::keyboard::character_view::inspect(app, hit.nodes, x, y);
    } else if layout.split.inspect(hit.nodes, divider, x, y) {
        // The point is on the divider between the two columns, which is
        // what was named.
    } else if layout.header.holds(x, y) {
        header(app, layout, &mut hit);
    } else if layout.in_use.area.holds(x, y) {
        in_use(app, layout, &mut hit);
    } else if layout.catalogue.area.holds(x, y) {
        catalogue(app, layout, &mut hit);
    } else {
        paint::status(app, layout.status).inspect(
            hit.nodes,
            x,
            y,
            &[layout::DEFINITION, app::STATUS_DEFINITION],
        );
    }
    nodes.finish(x, y)
}

fn header(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    let draw = [paint::TYPING_DRAW];
    hit.group(
        layout.header,
        "header",
        t("The keyboard the session types on"),
        &draw,
    );
    let _ = hit.text(layout.typing_name, &draw, || {
        app.typing_now()
            .unwrap_or(t("Nothing has said what it types"))
    }) || hit.label(layout.typing_heading, &draw, || t("Typing now"));
}

fn in_use(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    let column = &layout.in_use;
    let heading = [paint::HEADING_DRAW];
    let row_draw = [paint::IN_USE_DRAW];
    hit.group(
        column.area,
        "group",
        t("Layouts in use"),
        &[layout::DEFINITION],
    );
    if hit.label(column.heading, &heading, || t("In use")) {
        return;
    }
    if column.bar.press(hit.x, hit.y).is_some() {
        hit.nodes.push_rect(
            t("Scroll the layouts in use"),
            "scrollbar",
            true,
            column.bar.track,
            &[paint::SCROLLBAR_DRAW, layout::HIT_TEST, app::SCROLL_ACTION],
        );
        return;
    }
    if !column.viewport.holds(hit.x, hit.y) {
        return;
    }
    // Only the part of a box the column is not scrolled past is on the window.
    let seen = |area: Rect| area.intersect(column.viewport);
    if let Some(row) = column.rows.iter().find(|row| row.area.holds(hit.x, hit.y)) {
        let Some(entry) = app.in_use.get(row.at) else {
            return;
        };
        hit.nodes.push_rect(
            &entry.name,
            "button",
            app.in_use_available(row.at),
            seen(row.area),
            &[
                paint::IN_USE_DRAW,
                layout::HIT_TEST,
                app::IN_USE_ACTION,
                layout::DEFINITION,
            ],
        );
        let _ = hit.button(
            seen(row.remove),
            app.in_use_removable(row.at),
            &[paint::IN_USE_DRAW, layout::HIT_TEST, app::IN_USE_ACTION],
            || {
                crate::localization::message_with_detail(
                    "layout-take-off",
                    &[("layout", &entry.name)],
                    "layout-take-off-heading",
                    &entry.name,
                )
            },
        ) || hit.text(seen(row.name), &row_draw, || &entry.name)
            || hit.text(seen(row.note), &row_draw, || entry.code());
        return;
    }
    if column.rows.is_empty()
        && hit.text(seen(column.note), &row_draw, || {
            t("This desktop has not said what it types on.")
        })
    {
        return;
    }
    let btn = |action| [paint::BUTTON_DRAW, layout::HIT_TEST, action];
    if let Some((answer, (_, words))) = column
        .memory
        .iter()
        .zip(layout::MEMORY_MODES)
        .find(|(answer, _)| answer.row.holds(hit.x, hit.y))
    {
        hit.nodes.push_rect(
            t(words),
            choice::ROLE,
            app.layout_memory_available(),
            seen(answer.row),
            &[paint::MEMORY_DRAW, layout::HIT_TEST, app::MEMORY_ACTION],
        );
        return;
    }
    let _ = hit.label(seen(column.switch_heading), &heading, || t("Switch with"))
        || hit.button(seen(column.switch), true, &btn(app::SWITCH_ACTION), || {
            app.switch_name()
        })
        || hit.label(seen(column.memory_heading), &heading, || {
            t("When you switch windows")
        })
        || hit.label(seen(column.compose_heading), &heading, || t("Compose key"))
        || hit.button(
            seen(column.compose),
            true,
            &btn(app::COMPOSE_ACTION),
            || app.compose_name(),
        )
        || hit.button(
            seen(column.reset),
            app.chosen,
            &btn(app::RESET_ACTION),
            || t("Use the desktop's own keyboard"),
        )
        || hit.label(seen(column.input_method_heading), &heading, || {
            t("Input method")
        })
        || (column.input_method.holds(hit.x, hit.y) && {
            let (label, enabled) = app.input_method_button();
            hit.nodes.push_rect(
                &label,
                "button",
                enabled,
                seen(column.input_method),
                &btn(app::INPUT_METHOD_ACTION),
            );
            true
        });
}

fn catalogue(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    let column = &layout.catalogue;
    let draw = [paint::CATALOGUE_DRAW];
    hit.group(
        column.area,
        "group",
        t("Every layout this machine has"),
        &[layout::DEFINITION],
    );
    if hit.label(column.heading, &[paint::HEADING_DRAW], || t("Add a layout"))
        || hit.leaf(
            column.search,
            "text-field",
            true,
            &[paint::SEARCH_DRAW, layout::HIT_TEST, app::SEARCH_EDIT],
            || {
                let text = app.search.text();
                if text.is_empty() {
                    t("Search every layout this machine has")
                } else {
                    text
                }
            },
        )
    {
        return;
    }
    if column.bar.press(hit.x, hit.y).is_some() {
        hit.nodes.push_rect(
            t("Scroll the layouts"),
            "scrollbar",
            true,
            column.bar.track,
            &[paint::SCROLLBAR_DRAW, layout::HIT_TEST],
        );
        return;
    }
    if column.panel.holds(hit.x, hit.y) {
        hit.group(
            column.panel,
            "list",
            t("Layouts"),
            &[paint::CATALOGUE_DRAW, layout::DEFINITION],
        );
    }
    if let Some(row) = column.rows.iter().find(|row| row.area.holds(hit.x, hit.y)) {
        let Some(choice) = app
            .matches
            .get(row.at)
            .and_then(|at| app.catalogue.get(*at))
        else {
            return;
        };
        hit.nodes.push_rect(
            &choice.name,
            "button",
            true,
            row.area,
            &[
                paint::CATALOGUE_DRAW,
                layout::HIT_TEST,
                app::CATALOGUE_ACTION,
                layout::DEFINITION,
            ],
        );
        let _ = hit.text(row.code, &draw, || choice.code())
            || hit.text(row.name, &draw, || &choice.name);
    } else if column.rows.is_empty() {
        hit.text(column.note, &draw, || t("Nothing here is called that."));
    }
}

fn push_probes(probes: &mut Vec<(f64, f64)>, areas: impl IntoIterator<Item = Rect>) {
    for area in areas {
        if !area.is_empty() {
            probes.push((
                f64::from(area.x + area.width / 2),
                f64::from(area.centre_y()),
            ));
        }
    }
}

/// Enumerates UI nodes by probing box centers through `payload`, ensuring inventory cannot invent
/// roles, labels, regions, or source locations outside the point provider.
#[must_use]
pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    inventory_with_work(
        app,
        max_nodes,
        [
            app.foreground_work(),
            app.shortcuts.work(),
            app.super_escape.work(),
        ],
    )
}

fn inventory_with_work(
    app: &App,
    max_nodes: u32,
    work: [Option<&seeddesk_app_ui::inventory::WorkSnapshot>; 3],
) -> WidgetInventoryPayload {
    use seeddesk_app_ui::inventory::WorkState;
    // Lane work counters are incomparable across lanes; prefer active work over completed.
    let foreground = work
        .into_iter()
        .flatten()
        .find(|work| matches!(work.state, WorkState::Pending | WorkState::NeedsInput))
        .or(work[0]);
    let layout = layout::compute(app);
    let shortcuts_layout = app.shortcuts.open.then(|| shortcuts::layout(app));
    let mut probes = Vec::new();
    if app.characters.is_open() && !app.shortcuts.open {
        push_probes(&mut probes, crate::keyboard::character_view::probes(app));
    }
    if let Some(l) = &shortcuts_layout {
        push_probes(&mut probes, [l.bar.track, l.filter_bar.track, l.search]);
        if let Some(group) = &l.super_escape {
            push_probes(&mut probes, group.answers.iter().map(|a| a.row));
        }
        push_probes(&mut probes, l.controls.iter().map(|c| c.visible));
        push_probes(
            &mut probes,
            l.items.iter().map(|(_, r)| r.intersect(l.viewport)),
        );
        push_probes(&mut probes, [l.detail_text]);
    } else {
        push_probes(&mut probes, [layout.split.grip]);
    }
    push_probes(
        &mut probes,
        [
            layout.window,
            layout.header,
            layout.typing_heading,
            layout.typing_name,
            layout.in_use.area,
            layout.in_use.heading,
        ],
    );
    let seen = |area: Rect| area.intersect(layout.in_use.viewport);
    if layout.in_use.rows.is_empty() {
        push_probes(&mut probes, [layout.in_use.note].map(seen));
    }
    for row in &layout.in_use.rows {
        push_probes(
            &mut probes,
            [row.area, row.name, row.note, row.remove].map(seen),
        );
    }
    push_probes(
        &mut probes,
        layout.in_use.memory.iter().map(|answer| seen(answer.row)),
    );
    push_probes(
        &mut probes,
        [
            seen(layout.in_use.switch_heading),
            seen(layout.in_use.switch),
            seen(layout.in_use.memory_heading),
            seen(layout.in_use.compose_heading),
            seen(layout.in_use.compose),
            seen(layout.in_use.reset),
            seen(layout.in_use.input_method_heading),
            seen(layout.in_use.input_method),
            layout.in_use.bar.track,
            layout.catalogue.area,
            layout.catalogue.heading,
            layout.catalogue.search,
            layout.catalogue.panel,
            layout.catalogue.bar.track,
        ],
    );
    if layout.catalogue.rows.is_empty() {
        push_probes(&mut probes, [layout.catalogue.note]);
    }
    for row in &layout.catalogue.rows {
        push_probes(&mut probes, [row.area, row.name, row.code]);
    }
    push_probes(&mut probes, paint::status(app, layout.status).areas());

    let mut nodes = Vec::new();
    let mut identities = BTreeMap::<String, usize>::new();
    for (x, y) in probes {
        let Some(answer) = payload_with(app, &layout, shortcuts_layout.as_ref(), x, y) else {
            continue;
        };
        let mut parent = None;
        for node in answer.nodes {
            let interaction = interaction(app, &node);
            let identity = serde_json::to_string(&(parent, &node, interaction))
                .expect("The keyboard page's semantic nodes are serializable");
            let index = if let Some(index) = identities.get(&identity).copied() {
                index
            } else {
                let index = nodes.len();
                nodes.push(WidgetInventoryNode {
                    control_id: (node.role == "text-field")
                        .then(|| "keyboard-layout-search".to_owned())
                        .or_else(|| {
                            shortcuts_layout
                                .as_ref()
                                .and_then(|l| shortcuts::inventory_control_id_with(app, l, &node))
                        }),
                    value: (node.role == "text-field")
                        .then(|| app.search.inventory_value())
                        .flatten()
                        .or_else(|| {
                            (parent.is_none() && node.role == "page").then(|| {
                                seeddesk_app_ui::inventory::Value::scope(None, foreground.cloned())
                            })
                        }),
                    parent,
                    label: node.label,
                    role: node.role,
                    interaction,
                    sources: node.sources,
                    region: node.region,
                });
                identities.insert(identity, index);
                index
            };
            parent = Some(index);
        }
    }
    let nodes_total = nodes.len();
    let limit = usize::try_from(max_nodes)
        .unwrap_or(usize::MAX)
        .min(MAX_INVENTORY_NODES);
    nodes.truncate(limit);
    let mut answer = WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: Some(nodes_total),
        nodes_complete: nodes_total == nodes.len(),
        nodes,
    };
    while serde_json::to_vec(&answer)
        .expect("keyboard page inventory serialization")
        .len()
        > 256 * 1024
    {
        answer.nodes.pop();
        answer.nodes_complete = false;
    }
    answer
}

fn interaction(
    app: &App,
    node: &seeddesk_app_drawing::widget::WidgetNode,
) -> WidgetInteractionState {
    if node.role == split_pane::ROLE {
        return seeddesk_app_widgets::split_pane::interaction(app.in_use_split.has_keys()).into();
    }
    if node.role == choice::ROLE {
        // Matches an answer by its label against what stands, without binding keys.
        let memory = layout::MEMORY_MODES
            .into_iter()
            .find(|(_, words)| t(words) == node.label);
        let chosen = match memory {
            Some((mode, _)) => app.selected_layout_memory_mode() == Some(mode),
            None => app
                .super_escape
                .choice
                .is_some_and(|choice| choice.label() == node.label),
        };
        return choice::interaction(chosen, node.interactive, None);
    }
    let interactive = matches!(node.role, "button" | "tab" | "text-field" | "scrollbar");
    WidgetInteractionState {
        interactive,
        enabled: interactive && node.interactive,
        // A Search press places its caret and owns text input immediately.
        // The panel and scrollbar are not ordinary activation buttons.
        supports_press: node.interactive && matches!(node.role, "button" | "tab" | "text-field"),
        focused: (node.role == "text-field").then_some(app.searching),
        // Nothing here is ticked or opened. A layout in use is selected when
        // it is the one the session is typing in.
        checked: None,
        selected: (node.role == "tab" && app.shortcuts.open)
            .then(|| {
                app.shortcuts.filters().iter().any(|(filter, label, _)| {
                    *filter == app.shortcuts.filter && *label == node.label
                })
            })
            .or_else(|| {
                (node.role == "button")
                    .then(|| app.typing_now() == Some(node.label.as_str()))
                    .filter(|selected| *selected)
            })
            .or_else(|| {
                (node.role == "button")
                    .then(|| crate::keyboard::character_view::selected_node(app, &node.label))
                    .flatten()
            }),
        expanded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::fixture;
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::widget::{
        label_of, SceneRect, WidgetInspectionPayload as Payload, SCENE_UNITS_PER_PIXEL,
    };
    use seeddesk_app_widgets::status_line::Words;
    use seeddesk_settings_ui::test_support::inspect::assert_bounded_inventory_truncates;
    use seeddesk_settings_ui::test_support::{rect_centre as rc, PLAIN, SHIFT};

    fn window() -> App {
        let mut a = fixture::app();
        a.in_use = fixture::in_use(&a, "de,us", ",");
        a.keymap_changed(&fixture::keymap("de,us"));
        a
    }
    fn sc_win(h: i32) -> App {
        let mut a = window();
        (a.width, a.height, a.shortcuts.open) = (1000, h, true);
        a
    }
    fn talk(app: &str, lbl: &str, trig: &str, enabled: bool, live: bool) -> shortcuts::Row {
        shortcuts::Row {
            application: app.into(),
            application_label: lbl.into(),
            id: "talk".into(),
            description: "Push to talk".into(),
            trigger: Some(trig.into()),
            enabled,
            live,
            ..shortcuts::Row::default()
        }
    }
    fn run(app: &App, p: &[Probe<'_>]) -> Vec<Payload> {
        check_probes(1, p, |x, y| payload(app, x, y))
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
    fn wfind<'a>(i: &'a WidgetInventoryPayload, r: &str, l: &str) -> &'a WidgetInventoryNode {
        i.nodes
            .iter()
            .find(|n| (r.is_empty() || n.role == r) && wmatch(&n.label, l))
            .unwrap_or_else(|| panic!("no ({r:?}, {l:?})"))
    }
    fn cid_one<'a>(i: &'a WidgetInventoryPayload, id: &str) -> &'a WidgetInventoryNode {
        let mut m = i
            .nodes
            .iter()
            .filter(|n| n.control_id.as_deref() == Some(id));
        let found = m.next().unwrap_or_else(|| panic!("no control_id {id:?}"));
        assert!(m.next().is_none(), "duplicate control_id {id:?}");
        found
    }
    fn wcenter(n: &WidgetInventoryNode) -> (f64, f64) {
        let r = &n.region.spans[0].rectangle;
        let c = |a, b| (f64::from(a) + f64::from(b) / 2.0) / f64::from(SCENE_UNITS_PER_PIXEL);
        (c(r.x, r.width), c(r.y, r.height))
    }
    fn assert_winv(i: &WidgetInventoryPayload) {
        assert!(
            i.nodes_complete && i.nodes_total == Some(i.nodes.len()) && i.build_id == build_id()
        );
        for (idx, n) in i.nodes.iter().enumerate() {
            assert!(n.parent.is_none_or(|p| p < idx) && !n.label.is_empty());
            assert!(!n.sources.is_empty() && !n.region.spans.is_empty());
        }
    }

    #[test]
    fn chrome_probes_sources_wire_schema_divider_status_and_oob() {
        let mut app = window();
        let l = layout::compute(&app);
        let div_r = format!("page/{}", split_pane::ROLE);
        const DIV: &str = "Divider between the layouts in use and every layout this machine has";
        let a = run(
            &app,
            &[
                (rc(l.in_use.switch), "", "", true),
                (rc(l.typing_name), "", "German", false),
                (rc(l.in_use.reset), "", "", false),
                (rc(l.catalogue.rows[0].area), "", "", false),
                (rc(l.split.grip), &div_r, DIV, true),
                (rc(l.status), "page/status-bar", "Status bar", false),
            ],
        );
        assert!(a[0].nodes[0].role == "page" && a[0].nodes.last().unwrap().role == "button");
        assert_eq!(a[1].nodes.last().unwrap().role, "text");
        let rlast = a[2].nodes.len() - 1;
        assert_wire_schema(
            &a[2],
            rlast,
            SceneRect::from_logical(l.in_use.reset),
            256 * 1024,
        );
        let enc = assert_wire_schema(&a[3], 0, SceneRect::from_logical(l.window), 256 * 1024);
        let s0 = &enc["nodes"][0]["sources"][0];
        assert!(["build_id", "file", "line", "column", "purpose"]
            .iter()
            .all(|f| !s0[f].is_null()));
        assert_eq!(labels(&a[5]), ["Keyboard page", "Status bar"]);
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));

        let prefix = format!("{}/", seeddesk_app_drawing::this_package!());
        let areas = [
            l.window,
            l.header,
            l.typing_name,
            l.in_use.rows[0].area,
            l.in_use.rows[0].remove,
            l.in_use.switch,
            l.in_use.compose,
            l.in_use.reset,
            l.catalogue.search,
            l.catalogue.rows[0].area,
        ];
        let mut seen = 0;
        for area in areas {
            let (x, y) = rc(area);
            let ans = payload(&app, x, y).unwrap();
            assert_app_sources(&ans, &prefix, false);
            for s in ans.nodes.iter().flat_map(|n| &n.sources) {
                assert!(!s.path().ends_with("/inspect.rs"));
                seen += 1;
            }
        }
        assert!(seen > 20);
        let div = wfind(&inventory(&app, 128), split_pane::ROLE, "").interaction;
        assert!(div.interactive && !div.supports_press && div.focused == Some(false));

        app.message.say(Words::quiet("Now typing on German."));
        let said = paint::status(&app, l.status).message;
        run(
            &app,
            &[(
                rc(said),
                "page/status-bar/text",
                "Now typing on German.",
                false,
            )],
        );

        app.in_use = fixture::in_use(&app, "de", "");
        let (rx, ry) = rc(layout::compute(&app).in_use.rows[0].remove);
        app.press(rx, ry);
        app.release(rx, ry);
        assert!(app.message.is_trouble());
        let ref_lbl = label_of(app.message.text());
        let said = paint::status(&app, l.status).message;
        let ra = run(&app, &[(rc(said), "page/status-bar/text", &ref_lbl, false)]);
        let rsrc = &ra[0].nodes.last().unwrap().sources;
        assert!(rsrc.contains(&app::STATUS_DEFINITION) && rsrc.contains(&layout::DEFINITION));
        let _ = wfind(&inventory(&app, 128), "text", &ref_lbl);

        app.shortcuts.open = true;
        let (gx, gy) = rc(l.split.grip);
        assert!(payload(&app, gx, gy)
            .is_none_or(|p| p.nodes.iter().all(|n| n.role != split_pane::ROLE)));
        let (sx, sy) = rc(said);
        assert!(payload(&app, sx, sy)
            .unwrap()
            .nodes
            .iter()
            .all(|n| n.role != "status-bar"));
        let si = inventory(&app, 128);
        assert!(si
            .nodes
            .iter()
            .all(|n| n.role != "status-bar" && n.label != ref_lbl));
    }

    #[test]
    fn inventory_truncation_and_search_utf8_selection() {
        use seeddesk_ui::TextFieldKey;
        let mut app = window();
        let full = inventory(&app, 128);
        assert_winv(&full);
        assert_eq!(full.nodes[0].role, "page");
        let tf = wfind(&full, "text-field", "").interaction;
        assert!(tf.interactive && tf.focused == Some(true));
        let _ = wfind(&full, "button", "German");
        assert_bounded_inventory_truncates(&full, &inventory(&app, 3), 3);

        app.typing_here(false);
        let search = |a: &App| cid_one(&inventory(a, 128), "keyboard-layout-search").clone();
        let b = search(&app);
        assert!(b.interaction.focused == Some(false) && b.interaction.supports_press);
        let (x, y) = rc(layout::compute(&app).catalogue.search);
        assert!(
            app.press(x, y) && search(&app).interaction.focused == Some(true) && app.release(x, y)
        );
        assert!(app.key(app::Key::Character, PLAIN, Some("é文")));
        let e = search(&app);
        assert!(e.control_id == b.control_id && e.label != b.label);
        let v = serde_json::to_value(e.value.unwrap()).unwrap();
        assert!(v["text"] == "é文" && v["selection"]["cursor"] == 5);
        app.key(app::Key::Field(TextFieldKey::Left), SHIFT, None);
        let v = serde_json::to_value(search(&app).value.unwrap()).unwrap();
        assert!(v["selection"]["anchor"] == 5 && v["selection"]["cursor"] == 2);
        app.typing_here(false);
        assert!(search(&app).interaction.focused == Some(false));
        assert_eq!(
            serde_json::to_value(search(&app).value.unwrap()).unwrap(),
            v
        );
    }

    #[test]
    fn shortcut_identities_truncation_oversized_and_press_roundtrip() {
        use crate::keyboard::shortcuts::{layout as slayout, Row};
        use std::{cell::RefCell, rc::Rc};

        let mut app = sc_win(700);
        let apps = [
            "desktop:org.seeddesk.ShortcutAmber",
            "desktop:org.seeddesk.ShortcutBlue",
        ];
        app.shortcuts.rows = apps
            .into_iter()
            .map(|a| talk(a, "The same displayed application", "Ctrl+F10", true, true))
            .collect();
        let (amber, blue) = (app.shortcuts.rows[0].clone(), app.shortcuts.rows[1].clone());
        let ctrl = |a: &mut App, row: &Row, op: usize| {
            let idx = a
                .shortcuts
                .rows
                .iter()
                .position(|c| c.application == row.application && c.id == row.id)
                .unwrap();
            a.shortcuts.select(Some(idx));
            let id = row
                .control_id(["change", "enable", "disable", "forget"][op])
                .unwrap();
            let ans = inventory(a, 128);
            let n = cid_one(&ans, &id);
            assert_eq!(ans.nodes[n.parent.unwrap()].role, "group");
            let tgt = app::Target::ShortcutAction(idx, op);
            let rect = slayout(a)
                .controls
                .iter()
                .find(|c| c.target == tgt)
                .unwrap()
                .rectangle;
            let (x, y) = rc(rect);
            assert_eq!(shortcuts::target(a, x, y), Some(tgt));
            let pt = payload(a, x, y).unwrap();
            assert_payload(&pt, (x, y));
            let leaf = pt.nodes.last().unwrap();
            assert!(
                pt.nodes[1].role == "group" && leaf.label == n.label && leaf.region == n.region
            );
            (id, n.region.clone(), n.label.clone())
        };
        let (b, o) = (ctrl(&mut app, &amber, 0), ctrl(&mut app, &blue, 0));
        assert!(b.2 == o.2 && b.0 != o.0);
        app.shortcuts.rows.swap(0, 1);
        let re = ctrl(&mut app, &amber, 0);
        assert_eq!(re.0, b.0);
        let r1 = &mut app.shortcuts.rows[1];
        (r1.enabled, r1.live) = (false, false);
        r1.application_label = "A changed display name".into();
        r1.description = "A changed description".into();
        assert_eq!(ctrl(&mut app, &amber, 0), re);
        ctrl(&mut app, &amber, 1);
        app.shortcuts.rows.remove(1);
        assert!(inventory(&app, 128)
            .nodes
            .iter()
            .all(|n| n.control_id.as_ref() != Some(&b.0)));

        let mut papp = sc_win(700);
        let amber = talk(apps[0], "Shortcut Amber", "Ctrl+F10", true, true);
        let other = Row {
            id: "another-action".into(),
            ..amber.clone()
        };
        papp.shortcuts.rows = vec![other.clone(), amber.clone()];
        papp.shortcuts.select(Some(1));
        let sent = Rc::new(RefCell::new(Vec::new()));
        let obs_s = sent.clone();
        crate::keyboard::service::stand_a_desktop_up(move |body| {
            let req: serde_json::Value = serde_json::from_slice(body).unwrap();
            let en = req["operation"] != "disable";
            obs_s.borrow_mut().push(req);
            Ok(serde_json::to_vec(&serde_json::json!({
                "version": 1, "application": null, "reason": null, "next": null,
                "rows": [{"application": "desktop:org.seeddesk.ShortcutAmber",
                    "application_label": "Shortcut Amber", "id": "talk",
                    "description": "Push to talk", "trigger": "Ctrl+F9",
                    "enabled": en, "revoked": false, "live": true, "problem": null}],
            }))
            .unwrap())
        });
        for (i, op) in ["change", "disable", "enable"].into_iter().enumerate() {
            let ans = inventory(&papp, 128);
            let n = cid_one(&ans, &amber.control_id(op).unwrap());
            assert!(n.interaction.supports_press);
            let (x, y) = wcenter(n);
            assert!(papp.press(x, y) && sent.borrow().len() == i);
            assert!(papp.release(x, y) && sent.borrow().len() == i + 1);
            let exp = serde_json::json!({
                "service": "application_shortcuts", "version": 1, "operation": op,
                "application": amber.application, "id": "talk", "offset": 0,
            });
            let r1 = &papp.shortcuts.rows[1];
            assert!(sent.borrow()[i] == exp && papp.shortcuts.rows[0] == other);
            assert!(r1.trigger.as_deref() == Some("Ctrl+F9") && r1.enabled == (op != "disable"));
            assert!(r1.live && papp.shortcuts.reason.is_none());
        }

        let mut cut = sc_win(800);
        cut.shortcuts.rows = vec![
            talk(
                apps[0],
                "Shortcut Amber (org.seeddesk.ShortcutAmber)",
                "Ctrl+F10",
                true,
                true,
            ),
            talk(
                apps[1],
                "Shortcut Blue (org.seeddesk.ShortcutBlue)",
                "Ctrl+F10",
                false,
                false,
            ),
            talk("seedterm", "SeedTerm (seedterm)", "Ctrl+F9", true, false),
        ];
        let ans = inventory(&cut, 128);
        let st = |r: &Row| {
            let n = cid_one(&ans, &r.control_id("row").unwrap());
            assert_eq!(n.role, "button");
            n.label.clone()
        };
        let want = [
            "Shortcut Amber (org.seeddesk.ShortcutAmber): Push to talk — Ctrl+F10 — Enabled — Application re…",
            "Shortcut Blue (org.seeddesk.ShortcutBlue): Push to talk — Ctrl+F10 — Disabled — Application clo…",
            "SeedTerm (seedterm): Push to talk — Ctrl+F9 — Enabled — Application closed or not registered",
        ];
        for (row, w) in cut.shortcuts.rows.iter().zip(want) {
            assert_eq!(st(row), w);
        }
        assert!(cut.shortcuts.rows[..2]
            .iter()
            .all(|r| st(r).chars().count() == 96));

        let mut big = window();
        big.shortcuts.open = true;
        big.shortcuts.rows.push(Row {
            application: "a".repeat(128),
            id: "talk".into(),
            ..Row::default()
        });
        big.shortcuts.select(Some(0));
        let sl = slayout(&big);
        let c = sl.controls.iter().find(|c| c.label == "Change…").unwrap();
        let (x, y) = rc(c.rectangle);
        run(&big, &[((x, y), "", "Change…", true)]);
        assert_eq!(shortcuts::target(&big, x, y), Some(c.target));
        let ans = inventory(&big, 128);
        let btn = wfind(&ans, "", "Change…");
        assert!(btn.control_id.is_none() && ans.nodes[btn.parent.unwrap()].control_id.is_none());
    }

    #[test]
    fn pending_shortcut_work_is_reported_only_on_the_page_root() {
        use seeddesk_app_storage::owned_work::{Completion, OwnedWorkSlot};
        use seeddesk_app_ui::inventory::{Value, WorkSnapshot, WorkState};
        use std::sync::mpsc::{self, SyncSender};

        fn finish(slot: &mut OwnedWorkSlot<()>, send: SyncSender<()>) {
            send.send(()).unwrap();
            let rx = slot.try_receive().unwrap();
            slot.accept(&rx.token, Completion::Succeeded).unwrap();
        }
        fn pending(count: usize) -> (OwnedWorkSlot<()>, SyncSender<()>) {
            let mut slot = OwnedWorkSlot::default();
            for _ in 1..count {
                let (s, r) = mpsc::sync_channel(1);
                slot.start_foreground(|| r).unwrap();
                finish(&mut slot, s);
            }
            let (s, r) = mpsc::sync_channel(1);
            slot.start_foreground(|| r).unwrap();
            (slot, s)
        }
        let mut app = sc_win(700);
        let row = shortcuts::Row {
            application: "seedterm".into(),
            id: "talk".into(),
            description: "Push to talk".into(),
            ..Default::default()
        };
        app.shortcuts.rows.push(row);
        assert_eq!(app.foreground_work().unwrap().state, WorkState::Pending);
        app.poll();
        assert_eq!(app.foreground_work().unwrap().state, WorkState::Succeeded);
        let ((mut sc, sc_tx), (mut se, se_tx), (mut fg, fg_tx)) =
            (pending(2), pending(1), pending(3));
        let check = |w: [Option<&WorkSnapshot>; 3], exp: &WorkSnapshot| {
            let ans = inventory_with_work(&app, 512, w);
            assert!(ans.nodes_complete);
            let is_sc = |n: &&WidgetInventoryNode| matches!(n.value, Some(Value::Scope { .. }));
            let scs: Vec<_> = ans.nodes.iter().filter(is_sc).collect();
            assert!(scs.len() == 1 && scs[0].parent.is_none() && scs[0].role == "page");
            assert_eq!(scs[0].value, Some(Value::scope(None, Some(exp.clone()))));
            let grp = wfind(&ans, "", "Application shortcuts");
            assert!(grp.parent.is_some() && grp.value.is_none());
        };
        check(
            [
                fg.foreground_work(),
                sc.foreground_work(),
                se.foreground_work(),
            ],
            fg.foreground_work().unwrap(),
        );
        finish(&mut fg, fg_tx);
        check(
            [
                app.foreground_work(),
                sc.foreground_work(),
                se.foreground_work(),
            ],
            sc.foreground_work().unwrap(),
        );
        finish(&mut sc, sc_tx);
        check(
            [
                app.foreground_work(),
                sc.foreground_work(),
                se.foreground_work(),
            ],
            se.foreground_work().unwrap(),
        );
        finish(&mut se, se_tx);
        check(
            [
                app.foreground_work(),
                sc.foreground_work(),
                se.foreground_work(),
            ],
            app.foreground_work().unwrap(),
        );
        let awaiting = WorkSnapshot {
            identity: "1".into(),
            state: WorkState::NeedsInput,
        };
        check([app.foreground_work(), Some(&awaiting), None], &awaiting);
    }
}
