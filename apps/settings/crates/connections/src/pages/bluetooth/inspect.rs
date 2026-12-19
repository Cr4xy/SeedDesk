//! Report WidgetSource constants from the real layout, paint, and action modules, never defined
//! here.

use crate::pages::bluetooth::model::{DevicePresentation as _, StatePresentation as _};
use seeddesk_app_drawing::widget::{WidgetNode, WidgetSource, WidgetValue};
use seeddesk_app_services::regional;
use std::collections::BTreeMap;

use seeddesk_app_widgets::switch;

use crate::pages::bluetooth::app::{self, App, Target};
use crate::pages::bluetooth::geom::Rect;
use crate::pages::bluetooth::layout::{self, Layout};
use crate::pages::bluetooth::model::Device;
use crate::pages::bluetooth::paint;
use crate::pages::bluetooth::widget::{
    build_id, Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryNode,
    WidgetInventoryPayload, MAX_INVENTORY_NODES,
};
use crate::service_locale::text as tr;

/// First-match hit-test builder over one container's children.
struct Hit<'a> {
    nodes: &'a mut Hierarchy,
    x: f64,
    y: f64,
    done: bool,
}
impl<'a> Hit<'a> {
    fn new(nodes: &'a mut Hierarchy, x: f64, y: f64) -> Self {
        Self {
            nodes,
            x,
            y,
            done: false,
        }
    }
    fn push(
        &mut self,
        area: Rect,
        label: impl Into<String>,
        role: &'static str,
        interactive: bool,
        sources: &[WidgetSource],
    ) {
        if !self.done && area.holds(self.x, self.y) {
            self.nodes
                .push_rect(label, role, interactive, area, sources);
            self.done = true;
        }
    }
    fn btn(&mut self, area: Rect, label: impl Into<String>, action: WidgetSource) {
        self.push(
            area,
            label,
            "button",
            true,
            &[paint::BUTTON_DRAW, layout::HIT_TEST, action],
        );
    }
    fn check(&mut self, area: Rect, label: impl Into<String>, action: WidgetSource) {
        self.push(
            area,
            label,
            "checkbox",
            true,
            &[paint::CHECK_DRAW, layout::HIT_TEST, action],
        );
    }
    fn label(&mut self, area: Rect, label: impl Into<String>, source: WidgetSource) {
        self.push(area, label, "label", false, &[source]);
    }
}

/// Probe candidate regions through `inspect_at`, deduplicating the resulting
/// forest in order and truncating to `max_nodes`.
pub(super) fn collect_inventory<T>(
    probes: impl IntoIterator<Item = Rect>,
    max_nodes: u32,
    mut inspect_at: impl FnMut(f64, f64) -> Option<WidgetInspectionPayload>,
    mut target_at: impl FnMut(f64, f64) -> Option<T>,
    mut describe: impl FnMut(&WidgetNode, Option<&T>) -> (WidgetInteractionState, Option<WidgetValue>),
) -> WidgetInventoryPayload {
    let mut nodes: Vec<WidgetInventoryNode> = Vec::new();
    let mut seen = BTreeMap::<String, usize>::new();
    for area in probes.into_iter().filter(|area| !area.is_empty()) {
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        let Some(answer) = inspect_at(x, y) else {
            continue;
        };
        let target = target_at(x, y);
        let mut parent = None;
        for node in answer.nodes {
            let (interaction, value) = describe(&node, target.as_ref());
            let identity = serde_json::to_string(&(parent, &node, interaction))
                .expect("The Bluetooth page's semantic nodes are serializable");
            let at = if let Some(at) = seen.get(&identity).copied() {
                at
            } else {
                let at = nodes.len();
                nodes.push(WidgetInventoryNode {
                    control_id: None,
                    value,
                    parent,
                    label: node.label,
                    role: node.role,
                    interaction,
                    sources: node.sources,
                    region: node.region,
                });
                seen.insert(identity, at);
                at
            };
            parent = Some(at);
        }
    }
    let nodes_total = nodes.len();
    let limit = usize::try_from(max_nodes)
        .unwrap_or(usize::MAX)
        .min(MAX_INVENTORY_NODES);
    nodes.truncate(limit);
    WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: Some(nodes_total),
        nodes_complete: nodes_total == nodes.len(),
        nodes,
    }
}

/// Describe whatever this window drew at one surface-local point.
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
        crate::service_locale::text(paint::PAGE),
        "page",
        false,
        layout.window,
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );

    if let Some(panel) = &app.pairing {
        panel.inspect(&mut nodes, &app.text, x, y);
        return nodes.finish(x, y);
    }
    if let Some(forgetting) = &app.forgetting {
        forgetting.question.inspect(&mut nodes, x, y);
        return nodes.finish(x, y);
    }

    if layout.header.area.holds(x, y) {
        header(app, &layout, &mut nodes, x, y);
    } else if layout.toolbar.area.holds(x, y) {
        toolbar(app, &layout, &mut nodes, x, y);
    } else if layout.actions.area.holds(x, y) {
        actions(app, &layout, &mut nodes, x, y);
    } else if layout.list.area.holds(x, y) {
        list(app, &layout, &mut nodes, x, y);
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

fn header(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let h = &layout.header;
    let title = tr(paint::TITLE);
    nodes.push_rect(title, "header", false, h.area, &[paint::HEADER_DRAW]);
    let mut hit = Hit::new(nodes, x, y);
    hit.btn(h.files, super::exchange::label(), app::FILES_ACTION);
    hit.push(
        h.power,
        tr(paint::POWER),
        switch::ROLE,
        true,
        &[switch::DRAW, layout::HIT_TEST, app::POWER_ACTION],
    );
    hit.btn(
        h.next_adapter,
        paint::next_adapter_label(app),
        app::ADAPTER_ACTION,
    );
    hit.push(h.title, title, "title", false, &[paint::HEADER_DRAW]);
    hit.label(h.adapter, paint::adapter_line(app), paint::HEADER_DRAW);
}

fn toolbar(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let t = &layout.toolbar;
    nodes.push_rect(
        tr("Search and filter"),
        "toolbar",
        false,
        t.area,
        &[paint::TOOLBAR_DRAW],
    );
    let mut hit = Hit::new(nodes, x, y);
    hit.btn(t.search, app.search_label(), app::SEARCH_ACTION);
    hit.push(
        t.filter,
        tr(app::FILTER_HINT),
        "text-field",
        true,
        &[paint::FIELD_DRAW, layout::HIT_TEST, app::FILTER_ACTION],
    );
    hit.check(t.unnamed, tr(app::UNNAMED_LABEL), app::UNNAMED_ACTION);
}

fn actions(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let a = &layout.actions;
    nodes.push_rect(
        tr("What can be done with the selected device"),
        "toolbar",
        false,
        a.area,
        &[paint::ACTIONS_DRAW],
    );
    let about = app
        .selection()
        .map_or(tr(paint::NOTHING_SELECTED), |device| device.display_name());
    let mut hit = Hit::new(nodes, x, y);
    hit.btn(a.connect, app.connect_label(), app::CONNECT_ACTION);
    hit.btn(a.remember, tr("Remember"), app::REMEMBER_ACTION);
    hit.btn(a.forget, tr("Forget"), app::REMEMBER_ACTION);
    hit.check(a.trust, tr(app::TRUST_LABEL), app::TRUST_ACTION);
    hit.label(a.about, about, paint::ACTIONS_DRAW);
}

fn list(app: &App, layout: &Layout, nodes: &mut Hierarchy, x: f64, y: f64) {
    let list = &layout.list;
    nodes.push_rect(
        crate::service_locale::text("Devices"),
        "list",
        false,
        list.area,
        &[app::ROW_DEFINITION, paint::LIST_DRAW],
    );
    if !list.bar.thumb.is_empty() && list.bar.track.holds(x, y) {
        nodes.push_rect(
            crate::service_locale::text("How far down the list is"),
            "scrollbar",
            false,
            list.bar.track,
            &[paint::LIST_DRAW],
        );
        return;
    }
    if let Some(heading) = list
        .headings
        .iter()
        .find(|heading| heading.area.holds(x, y))
    {
        nodes.push_rect(
            heading.state.heading(),
            "group-heading",
            false,
            heading.area.intersect(list.rows_area),
            &[app::ROW_DEFINITION, paint::LIST_DRAW],
        );
        return;
    }
    let Some(placed) = list.rows.iter().find(|row| row.area.holds(x, y)) else {
        if list.rows.is_empty() && list.note.holds(x, y) {
            nodes.push_rect(
                crate::service_locale::text(paint::EMPTY_LIST),
                "label",
                false,
                list.note,
                &[paint::LIST_DRAW],
            );
        }
        return;
    };
    let Some(device) = app.visible().get(placed.at).copied().cloned() else {
        return;
    };
    nodes.push_rect(
        device.display_name().to_owned(),
        "list-item",
        true,
        placed.area.intersect(list.rows_area),
        &[
            app::ROW_DEFINITION,
            paint::ROW_DRAW,
            layout::HIT_TEST,
            app::SELECT_ACTION,
        ],
    );
    inside_row(&device, placed, nodes, x, y);
}

fn inside_row(
    device: &Device,
    placed: &crate::pages::bluetooth::layout::DeviceRowLayout,
    nodes: &mut Hierarchy,
    x: f64,
    y: f64,
) {
    let mut hit = Hit::new(nodes, x, y);
    hit.push(
        placed.signal,
        device.reach_word(),
        "signal-meter",
        false,
        &[paint::SIGNAL_DRAW],
    );
    hit.label(placed.state, device.state().word(), paint::ROW_DRAW);
    if let Some(battery) = device.battery {
        let label = crate::service_locale::format(
            "{battery}% left",
            &[("battery", &regional::integer(battery).to_string())],
        );
        hit.label(placed.battery, label, paint::ROW_DRAW);
    }
    hit.label(placed.name, device.display_name(), paint::ROW_DRAW);
    hit.label(placed.detail, paint::detail_line(device), paint::ROW_DRAW);
    hit.push(
        placed.mark,
        device.state().word(),
        "status-mark",
        false,
        &[paint::ROW_DRAW],
    );
}

/// Probes box centers through [`payload`] so the inventory cannot report any role, label, region,
/// or source location that point inspection would not return.
#[must_use]
pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    let layout = layout::compute(app);
    let probes: Vec<Rect> = if let Some(panel) = &app.pairing {
        let placed = panel.layout(&app.text);
        std::iter::once(placed.panel)
            .chain([placed.content, panel.field_area(&app.text)])
            .chain(placed.buttons)
            .collect()
    } else if let Some(placed) = app
        .forgetting
        .as_ref()
        .and_then(|forgetting| forgetting.question.placed())
    {
        placed.areas().collect()
    } else {
        let mut areas = vec![
            layout.window,
            layout.header.area,
            layout.header.title,
            layout.header.adapter,
            layout.header.power,
            layout.header.files,
            layout.header.next_adapter,
            layout.toolbar.area,
            layout.toolbar.search,
            layout.toolbar.filter,
            layout.toolbar.unnamed,
            layout.list.area,
            layout.list.note,
            layout.list.bar.track,
        ];
        areas.extend(
            layout
                .list
                .headings
                .iter()
                .map(|h| h.area.intersect(layout.list.rows_area)),
        );
        for row in &layout.list.rows {
            areas.extend([
                row.area.intersect(layout.list.rows_area),
                row.mark,
                row.name,
                row.detail,
                row.battery,
                row.state,
                row.signal,
            ]);
        }
        areas.extend([
            layout.actions.area,
            layout.actions.connect,
            layout.actions.remember,
            layout.actions.forget,
            layout.actions.trust,
            layout.actions.about,
        ]);
        areas.extend(paint::status(app, layout.status).areas());
        areas
    };
    collect_inventory(
        probes,
        max_nodes,
        |x, y| payload(app, x, y),
        |x, y| layout.target(x, y),
        |node, target| (interaction(app, node.interactive, target.copied()), None),
    )
}

/// What is exactly true of one node, out of the same hit test the pointer uses.
fn interaction(app: &App, interactive: bool, target: Option<Target>) -> WidgetInteractionState {
    if app.pairing.is_some() || app.forgetting.is_some() {
        return WidgetInteractionState {
            interactive,
            enabled: interactive,
            supports_press: interactive,
            ..WidgetInteractionState::default()
        };
    }
    let Some(target) = target.filter(|_| interactive) else {
        return WidgetInteractionState::default();
    };
    let enabled = app.enabled(target);
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused: (target == Target::Filter).then_some(true),
        checked: match target {
            Target::Unnamed => Some(app.show_unnamed),
            Target::Trust => Some(app.selection().is_some_and(|device| app.trusted(device))),
            Target::Power => Some(app.powered()),
            Target::Search => Some(app.searching()),
            _ => None,
        },
        selected: match target {
            Target::Row(at) => Some(
                app.visible()
                    .get(at)
                    .is_some_and(|device| app.selected.as_deref() == Some(&device.path)),
            ),
            _ => None,
        },
        expanded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{inventory, payload};
    use crate::pages::bluetooth::app::{self, App, Target};
    use crate::pages::bluetooth::geom::Rect;
    use crate::pages::bluetooth::widget::MAX_INVENTORY_NODES;
    use crate::pages::bluetooth::{fixture, layout};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::{
        build_id, SceneRect, WidgetInspectionPayload as Payload, WidgetInventoryNode as WNode,
        WidgetInventoryPayload as WInv,
    };
    use seeddesk_settings_ui::test_support::inspect::assert_bounded_inventory_truncates;
    use seeddesk_settings_ui::test_support::rect_centre as rc;

    fn chk_src(a: &Payload) {
        assert_app_sources(a, pf!("src/pages/bluetooth/"), true);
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

    #[test]
    fn chrome_rows_status_and_wire_schema_probes() {
        let mut app = fixture::app();
        let l = layout::compute(&app);
        let row0 = l.list.rows[0];
        let st_msg = crate::pages::bluetooth::paint::status(&app, l.status).message;
        let la = l.list.area;
        let empty = Rect::new(la.x, la.bottom() - 8, la.width, 4);
        let c = l.actions.connect;
        let conn = (f64::from(c.x + 4), f64::from(c.centre_y()));
        const REST: &str = "2 devices, 1 connected, searching.";
        const RL: &str = "page/list/list-item/label";
        const RS: &str = "page/list/list-item/signal-meter";
        let ps = [
            (
                rc(l.toolbar.search),
                "page/toolbar/button",
                "Stop searching",
                true,
            ),
            (rc(row0.name), RL, "Studio Headset", false),
            (rc(row0.signal), RS, "", false),
            (rc(row0.battery), RL, "72% left", false),
            (
                rc(l.list.headings[0].area),
                "page/list/group-heading",
                "",
                false,
            ),
            (rc(empty), "page/list", "", false),
            (rc(st_msg), "page/status-bar/text", REST, false),
            (conn, "", "", true),
        ];
        let a = run(&app, &ps);
        assert_eq!(
            labels(&a[0]),
            ["Bluetooth page", "Search and filter", "Stop searching"]
        );
        assert!(a[0].nodes[..2].iter().all(|n| !n.interactive));
        assert!(a[1].nodes[2].label == "Studio Headset" && a[1].nodes[2].interactive);
        assert_eq!(labels(&a[6]), ["Bluetooth page", "Status bar", REST]);
        let (last, sr) = (a[7].nodes.len() - 1, SceneRect::from_logical(c));
        assert_wire_schema(&a[7], last, sr, 256 * 1024);
        assert!(serde_json::to_string(&a[7])
            .unwrap()
            .contains("\"hit_test\""));

        let reason = "This machine is not running a Bluetooth service.";
        app.trouble = Some(reason.into());
        let tr = crate::pages::bluetooth::paint::status(&app, l.status).message;
        run(&app, &[(rc(tr), "page/status-bar/text", reason, false)]);
        let _ = wfind(&inventory(&app, 128), "text", reason);
    }

    #[test]
    fn inventory_states_truncation_and_empty_window() {
        let mut app = fixture::app();
        app.selected = Some(fixture::HEADSET.into());
        let ans = inventory(&app, 128);
        assert_winv(&ans);
        let srch = wfind(&ans, "button", "Stop searching").interaction;
        assert!(srch.interactive && srch.enabled && srch.checked == Some(true));
        assert!(wfind(&ans, "button", "Disconnect").interaction.enabled);
        assert!(!wfind(&ans, "button", "Remember").interaction.enabled);
        let row = wfind(&ans, "list-item", "Studio Headset");
        assert!(row.interaction.selected == Some(true) && row.parent.is_some());

        let crowd = fixture::crowded(30);
        let full = inventory(&crowd, u32::MAX);
        assert!(full.nodes.len() <= MAX_INVENTORY_NODES);
        assert_bounded_inventory_truncates(&full, &inventory(&crowd, 4), 4);

        let mut empty = App::new(fixture::text());
        let ei = inventory(&empty, 128);
        let _ = wfind(&ei, "page", "Bluetooth page");
        let is_eb = |n: &&WNode| n.interaction.enabled && n.role == "button";
        let lbls: Vec<_> = ei
            .nodes
            .iter()
            .filter(is_eb)
            .map(|n| n.label.as_str())
            .collect();
        assert_eq!(lbls, [crate::pages::bluetooth::exchange::label()]);
        let un = wfind(&ei, "checkbox", app::UNNAMED_LABEL).interaction;
        assert!(un.interactive && un.enabled && un.supports_press && un.checked == Some(false));
        assert!(!empty.enabled(Target::Power));
        fixture::press(&mut empty, Target::Files);
        assert!(empty.effects == [app::Effect::OpenFiles] && empty.snapshot.adapters.is_empty());
        assert!(empty.snapshot.devices.is_empty());
    }

    #[test]
    fn out_of_bounds_and_grid_sweep_sources_and_containment() {
        let app = fixture::app();
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));
        let sz = (app.width, app.height);
        assert_grid(sz, (7, 7), 0, false, |x, y| payload(&app, x, y));
        let crowd = fixture::crowded(30);
        let mut seen = 0;
        assert_grid((crowd.width, crowd.height), (3, 3), 0, false, |x, y| {
            let a = payload(&crowd, x, y)?;
            chk_src(&a);
            seen += 1;
            Some(a)
        });
        assert!(seen > 100, "only {seen} answers");
    }
}
