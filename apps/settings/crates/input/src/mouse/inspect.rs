//! Inspection builds from `crate::mouse::layout` so reported regions match painting and
//! hit-testing. `WidgetSource` constants live at the actual paint/action sites rather than here so
//! reports point to real implementations.

use crate::localization::text as t;
use std::collections::BTreeMap;

use seeddesk_app_drawing::widget::WidgetNode;
use seeddesk_app_widgets::chart::{series, Part};
use seeddesk_app_widgets::choice;
use seeddesk_app_widgets::slider;
use seeddesk_app_widgets::split_pane;

use crate::mouse::app::{self, App, Target};
use crate::mouse::geom::Rect;
use crate::mouse::layout::{self, ChoiceCard, Layout};
use crate::mouse::model::{self, Switch, Touchpad, BUTTON_NAMES};
use crate::mouse::paint;
use crate::mouse::service::Device;
use crate::mouse::widget::{
    build_id, Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryNode,
    WidgetInventoryPayload, WidgetSource, MAX_INVENTORY_NODES,
};

#[must_use]
pub fn device_label(device: &Device) -> String {
    crate::localization::message_with_detail(
        "device-label",
        &[("kind", device.kind.word()), ("device", &device.name)],
        "Pointing devices",
        &device.name,
    )
}

struct Hit<'a> {
    nodes: &'a mut Hierarchy,
    x: f64,
    y: f64,
}

impl Hit<'_> {
    fn group(
        &mut self,
        label: impl Into<String>,
        role: &'static str,
        area: Rect,
        src: &[WidgetSource],
    ) {
        self.nodes.push_rect(label, role, false, area, src);
    }

    fn leaf<S: Into<String>>(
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

    fn text<S: Into<String>>(
        &mut self,
        area: Rect,
        src: &[WidgetSource],
        label: impl FnOnce() -> S,
    ) -> bool {
        self.leaf(area, "text", false, src, label)
    }

    fn label<S: Into<String>>(
        &mut self,
        area: Rect,
        src: &[WidgetSource],
        label: impl FnOnce() -> S,
    ) -> bool {
        self.leaf(area, "label", false, src, label)
    }

    fn button<S: Into<String>>(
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
    payload_with(app, &layout, x, y)
}

fn payload_with(app: &App, layout: &Layout, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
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
        t("Mouse & Touchpad page"),
        "page",
        layout.window,
        &[layout::DEFINITION, paint::WINDOW_DRAW],
    );
    let divider = split_pane::Described {
        first: t("the pointing devices"),
        second: t("their settings"),
        placed: layout::RAIL_SPLIT,
    };
    if layout.split.inspect(hit.nodes, divider, x, y) {
        return nodes.finish(x, y);
    }
    if layout.header.holds(x, y) {
        header(app, layout, &mut hit);
    } else if layout.settings_bar.press(x, y).is_some() {
        scrollbar(
            &mut hit,
            layout.settings_bar.track,
            t("Scroll the device settings"),
        );
    } else if layout.rail.area.holds(x, y) {
        rail(app, layout, &mut hit);
    } else if layout.status.holds(x, y) {
        paint::status(app, layout.status).inspect(
            hit.nodes,
            x,
            y,
            &[layout::DEFINITION, app::STATUS_DEFINITION],
        );
    } else if app.device().is_none() {
        let (title, detail) = app.empty_message();
        let _ = hit.text(layout.note, &[paint::WINDOW_DRAW], || title)
            || hit.text(layout.note_detail, &[paint::WINDOW_DRAW], || detail);
    } else if !layout.in_settings(x, y) {
        // Scrolled out of the opening the settings are seen through, so
        // nothing of them is drawn at this point however far its box slid.
    } else if layout.touchpad.area.holds(x, y) {
        touchpad(app, layout, &mut hit);
    } else if layout.speed.area.holds(x, y) {
        speed(app, layout, &mut hit);
    } else if layout.acceleration.card.area.holds(x, y) {
        acceleration(app, layout, &mut hit);
    } else if let Some(entry) = layout.switches.iter().find(|e| e.card.area.holds(x, y)) {
        switch(app, entry.switch, &entry.card, &mut hit);
    } else if let Some(card) = layout.wheel.filter(|wheel| wheel.area.holds(x, y)) {
        wheel(app, &card, &mut hit);
    } else if layout.practice.area.holds(x, y) {
        practice(app, layout, &mut hit);
    }
    nodes.finish(x, y)
}

fn scrollbar(hit: &mut Hit<'_>, track: Rect, label: &str) {
    hit.nodes.push_rect(
        label,
        "scrollbar",
        true,
        track,
        &[paint::SCROLLBAR_DRAW, layout::HIT_TEST, app::SCROLL_ACTION],
    );
}

fn header(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    hit.group(
        t("The device being changed"),
        "header",
        layout.header,
        &[paint::HEADER_DRAW],
    );
    let action_src = if layout.header_action == Target::ForgetHistory {
        app::FORGET_HISTORY_ACTION
    } else {
        app::RESET_ACTION
    };
    let _ = hit.button(
        layout.refresh,
        true,
        &[paint::BUTTON_DRAW, layout::HIT_TEST, app::REFRESH_ACTION],
        || t("Refresh"),
    ) || hit.button(
        layout.reset,
        layout.enabled(app, layout.header_action),
        &[paint::BUTTON_DRAW, layout::HIT_TEST, action_src],
        || paint::header_action_label(app, layout.header_action),
    ) || hit.label(layout.title, &[paint::HEADER_DRAW], || {
        paint::header_subject(app).0
    }) || (app.device().is_some()
        && hit.text(layout.subtitle_area(), &[paint::HEADER_DRAW], || {
            paint::header_subject(app).1
        }));
}

fn rail(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    let draw = [paint::RAIL_DRAW];
    hit.group(
        t("Pointing devices"),
        "list",
        layout.rail.area,
        &[layout::DEFINITION, paint::RAIL_DRAW],
    );
    if hit.label(layout.rail.heading, &draw, || paint::device_heading(app))
        || hit.button(
            layout.rail.filter,
            true,
            &[paint::BUTTON_DRAW, layout::HIT_TEST, app::FILTER_ACTION],
            || app.filter_label(),
        )
    {
        return;
    }
    if layout.rail.bar.press(hit.x, hit.y).is_some() {
        scrollbar(hit, layout.rail.bar.track, t("Scroll the pointing devices"));
        return;
    }
    if let Some(row) = layout
        .rail
        .rows
        .iter()
        .find(|row| row.area.holds(hit.x, hit.y))
    {
        let Some(device) = app.inventory.devices.get(row.at) else {
            return;
        };
        hit.nodes.push_rect(
            device_label(device),
            "button",
            true,
            row.area,
            &[
                paint::RAIL_DRAW,
                layout::HIT_TEST,
                app::DEVICE_ACTION,
                layout::DEFINITION,
            ],
        );
        let _ = hit.text(row.name, &draw, || &device.name)
            || hit.text(row.note, &draw, || paint::device_note(app, row.at));
        return;
    }
    if layout.rail.rows.is_empty() {
        hit.text(layout.rail.note, &draw, || app.rail_note());
    }
}

fn speed(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    hit.group(
        t("Pointer speed"),
        "group",
        layout.speed.area,
        &[layout::DEFINITION, paint::SPEED_DRAW],
    );
    let step_src = [paint::SPEED_DRAW, layout::HIT_TEST, app::SPEED_ACTION];
    let _ = hit.button(
        layout.speed.slower,
        layout.enabled(app, Target::Step(-1)),
        &step_src,
        || t("Pointer speed: slower"),
    ) || hit.button(
        layout.speed.faster,
        layout.enabled(app, Target::Step(1)),
        &step_src,
        || t("Pointer speed: faster"),
    ) || hit.leaf(
        layout.speed_strip(),
        slider::ROLE,
        app.changeable() && app.offers_speed(),
        &[slider::DRAW, layout::HIT_TEST, app::SPEED_ACTION],
        || paint::speed_reading(app),
    ) || hit.text(layout.speed.reading, &[paint::SPEED_DRAW], || {
        paint::speed_reading(app)
    });
}

fn acceleration(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    let figure = &layout.acceleration;
    if figure.graph.holds(hit.x, hit.y) {
        hit.group(
            Switch::Acceleration.title(),
            "group",
            figure.card.area,
            &[layout::DEFINITION, paint::SWITCH_DRAW],
        );
        let part = figure.chart.inspect(
            hit.nodes,
            hit.x,
            hit.y,
            t(layout::FIGURE_LABEL),
            false,
            &[layout::DEFINITION],
        );
        if part == Some(Part::Plot) {
            // The curves say how the hand's speed becomes the pointer's, not
            // how fast either is, so a point on one has no figure to read.
            series::inspect_with(
                &figure.chart,
                hit.nodes,
                (hit.x, hit.y),
                &figure.series(),
                layout::CURVE_REGIONS,
                &[layout::DEFINITION],
                &|_, _| None,
            );
        }
        return;
    }
    switch(app, Switch::Acceleration, &layout.acceleration.card, hit);
}

#[allow(clippy::too_many_arguments)]
fn choice_card(
    hit: &mut Hit<'_>,
    card: &ChoiceCard,
    title: &str,
    explanation: &str,
    enabled: bool,
    answer_label: impl Fn(usize) -> String,
    draw: WidgetSource,
    action: WidgetSource,
    definition: WidgetSource,
) {
    hit.group(
        title,
        "group",
        card.area,
        &[layout::DEFINITION, draw, definition],
    );
    let answer_src = [draw, layout::HIT_TEST, action, definition];
    for (answer, area) in card.answers.iter().enumerate() {
        if hit.leaf(*area, choice::ROLE, enabled, &answer_src, || {
            answer_label(answer)
        }) {
            return;
        }
    }
    let _ = hit.label(card.title, &[draw], || title)
        || hit.text(card.explanation, &[draw], || explanation);
}

fn touchpad(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    choice_card(
        hit,
        &layout.touchpad,
        Touchpad::title(),
        paint::touchpad_explanation(app),
        app.offers_enabled(),
        Touchpad::label,
        paint::TOUCHPAD_DRAW,
        app::TOUCHPAD_ACTION,
        model::TOUCHPAD_DEFINITION,
    );
}

fn switch(app: &App, which: Switch, card: &ChoiceCard, hit: &mut Hit<'_>) {
    let explanation = if app.offers(which) {
        which.explanation()
    } else {
        t("This device does not offer it.")
    };
    choice_card(
        hit,
        card,
        which.title(),
        explanation,
        app.changeable() && app.offers(which),
        |answer| which.label(answer),
        paint::SWITCH_DRAW,
        app::SWITCH_ACTION,
        model::SWITCH_DEFINITION,
    );
}

fn wheel(app: &App, card: &layout::WheelLayout, hit: &mut Hit<'_>) {
    let draw = [paint::WHEEL_DRAW];
    hit.group(
        t("Wheel scroll amount"),
        "group",
        card.area,
        &[
            layout::DEFINITION,
            paint::WHEEL_DRAW,
            model::WHEEL_DEFINITION,
        ],
    );
    if let Some(answer) = choice::hit(&card.answers, hit.x, hit.y) {
        hit.nodes.push_rect(
            model::wheel_label(answer),
            choice::ROLE,
            app.offers_wheel_scroll_factor(),
            card.answers[answer],
            &[
                paint::WHEEL_DRAW,
                layout::HIT_TEST,
                app::WHEEL_ACTION,
                model::WHEEL_DEFINITION,
            ],
        );
        return;
    }
    let _ = hit.label(card.reading, &draw, || paint::wheel_amount_reading(app))
        || hit.text(card.explanation, &draw, || paint::wheel_explanation(app));
}

fn practice(app: &App, layout: &Layout, hit: &mut Hit<'_>) {
    let draw = [paint::PRACTICE_DRAW];
    let p = &layout.practice;
    hit.group(
        t("Try it here"),
        "group",
        p.area,
        &[layout::DEFINITION, paint::PRACTICE_DRAW],
    );
    // Report the practice pad as a single `"canvas"` leaf rather than exposing individual trail
    // segments.
    if hit.leaf(
        p.pad,
        "canvas",
        false,
        &[paint::PRACTICE_DRAW, layout::HIT_TEST],
        || t("Practice area"),
    ) {
        return;
    }
    if let Some((index, lamp)) = p
        .lamps
        .iter()
        .enumerate()
        .find(|(_, l)| l.holds(hit.x, hit.y))
    {
        let state = if app.practice.buttons[index] {
            t("held")
        } else {
            t("not held")
        };
        hit.nodes.push_rect(
            crate::localization::message(
                "practice-button",
                &[("button", t(BUTTON_NAMES[index])), ("state", state)],
            ),
            "text",
            false,
            *lamp,
            &draw,
        );
        return;
    }
    let _ = hit.text(p.wheel, &draw, || paint::wheel_reading(app))
        || hit.text(p.peak, &draw, || paint::peak_reading(app))
        || hit.label(p.heading, &draw, || t("Try it here"));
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

/// Probes layout box centres through `payload` so `inventory` cannot report a role, label, region,
/// or source location that point inspection disagrees with.
#[must_use]
pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    let layout = layout::compute(app);
    let mut probes = Vec::new();
    let choice_areas =
        |c: &ChoiceCard| [c.area, c.title, c.explanation, c.answers[0], c.answers[1]];
    push_probes(
        &mut probes,
        [
            layout.window,
            layout.header,
            layout.title,
            layout.subject,
            layout.association,
            layout.refresh,
            layout.reset,
            layout.split.grip,
            layout.rail.area,
            layout.rail.heading,
            layout.rail.filter,
            layout.rail.bar.track,
            layout.settings_bar.track,
        ],
    );
    if layout.rail.rows.is_empty() {
        push_probes(&mut probes, [layout.rail.note]);
    }
    for row in &layout.rail.rows {
        push_probes(&mut probes, [row.area, row.name, row.note]);
    }
    if app.device().is_none() {
        push_probes(&mut probes, [layout.note, layout.note_detail]);
    } else {
        push_probes(&mut probes, choice_areas(&layout.touchpad));
        push_probes(
            &mut probes,
            [
                layout.speed.area,
                layout.speed.reading,
                layout.speed.slower,
                layout.speed.faster,
                layout.speed_strip(),
                layout.acceleration.graph,
            ],
        );
        for (_, card) in layout.switch_cards() {
            push_probes(&mut probes, choice_areas(card));
        }
        if let Some(wheel) = &layout.wheel {
            push_probes(&mut probes, [wheel.area, wheel.reading, wheel.explanation]);
            push_probes(&mut probes, wheel.answers);
        }
        push_probes(
            &mut probes,
            [
                layout.practice.area,
                layout.practice.heading,
                layout.practice.peak,
                layout.practice.pad,
            ],
        );
        push_probes(&mut probes, layout.practice.lamps);
        push_probes(&mut probes, [layout.practice.wheel]);
    }
    push_probes(&mut probes, paint::status(app, layout.status).areas());

    let mut nodes = Vec::new();
    let mut identities = BTreeMap::<String, usize>::new();
    for (x, y) in probes {
        let Some(answer) = payload_with(app, &layout, x, y) else {
            continue;
        };
        let device = layout
            .rail
            .rows
            .iter()
            .find(|row| row.area.holds(x, y))
            .and_then(|row| app.inventory.devices.get(row.at))
            .map(|device| device.device);
        let mut parent = None;
        for node in answer.nodes {
            let interaction = interaction(app, &node, device);
            let identity = serde_json::to_string(&(parent, &node, interaction))
                .expect("The mouse page's semantic nodes are serializable");
            let index = if let Some(index) = identities.get(&identity).copied() {
                index
            } else {
                let index = nodes.len();
                nodes.push(WidgetInventoryNode {
                    control_id: None,
                    value: (parent.is_none() && node.role == "page").then(|| {
                        seeddesk_app_ui::inventory::Value::scope(
                            None,
                            app.foreground_work().cloned(),
                        )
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
    WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: Some(nodes_total),
        nodes_complete: nodes_total == nodes.len(),
        nodes,
    }
}

fn chosen_of(app: &App, label: &str) -> Option<bool> {
    for answer in 0..2 {
        if label == Touchpad::label(answer) {
            return Some(app.enabled() == Some(Touchpad::enabled_by(answer)));
        }
    }
    for answer in 0..model::WHEEL_ANSWERS {
        if label == model::wheel_label(answer) {
            return Some(app.wheel_answer() == Some(answer));
        }
    }
    for switch in Switch::ALL {
        for answer in 0..2 {
            if label == switch.label(answer) {
                return Some(app.answer(switch) == Some(answer));
            }
        }
    }
    None
}

fn interaction(app: &App, node: &WidgetNode, device: Option<u64>) -> WidgetInteractionState {
    if node.role == split_pane::ROLE {
        return seeddesk_app_widgets::split_pane::interaction(app.rail_split.has_keys()).into();
    }
    if node.role == slider::ROLE {
        return slider::interaction(node.interactive, None);
    }
    if node.role == choice::ROLE {
        // Choice segments do not take keyboard focus on this page, so `focused` is `None`.
        return choice::interaction(
            chosen_of(app, &node.label).unwrap_or(false),
            node.interactive,
            None,
        );
    }
    if node.role == "scrollbar" {
        return WidgetInteractionState {
            interactive: true,
            enabled: node.interactive,
            ..WidgetInteractionState::default()
        };
    }
    let interactive = node.role == "button";
    WidgetInteractionState {
        interactive,
        enabled: interactive && node.interactive,
        // Do not advertise `supports_press` on the practice pad (`node.interactive == false`); it
        // is moved across, not clicked as a button.
        supports_press: interactive && node.interactive,
        focused: None,
        checked: None,
        selected: node
            .sources
            .contains(&app::DEVICE_ACTION)
            .then(|| device.is_some_and(|device| app.selected == Some(device))),
        expanded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::app::{NOTHING_CONNECTED, NOTHING_CONNECTED_DETAIL};
    use crate::mouse::service::Inventory;
    use crate::mouse::{fixture, theme};
    use seeddesk_app_drawing::inspect_test_support::*;
    use seeddesk_app_drawing::package_file as pf;
    use seeddesk_app_drawing::widget::WidgetInspectionPayload as Payload;
    use seeddesk_app_widgets::chart;
    use seeddesk_settings_ui::test_support::inspect::assert_bounded_inventory_truncates;
    use seeddesk_settings_ui::test_support::rect_centre as rc;

    fn full(app: &App) -> WidgetInventoryPayload {
        super::inventory(app, MAX_INVENTORY_NODES as u32)
    }
    fn chk_src(a: &Payload) {
        assert_app_sources(a, pf!("src/mouse/"), true);
        let ok = a
            .nodes
            .iter()
            .flat_map(|n| &n.sources)
            .all(|s| !s.path().ends_with("/inspect.rs"));
        assert!(ok, "source named inspect.rs");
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
    fn wfind_opt<'a>(
        i: &'a WidgetInventoryPayload,
        r: &str,
        l: &str,
    ) -> Option<&'a WidgetInventoryNode> {
        i.nodes
            .iter()
            .find(|n| (r.is_empty() || n.role == r) && wmatch(&n.label, l))
    }
    fn wfind<'a>(i: &'a WidgetInventoryPayload, r: &str, l: &str) -> &'a WidgetInventoryNode {
        wfind_opt(i, r, l).unwrap_or_else(|| panic!("no ({r:?}, {l:?})"))
    }
    fn wi(i: &WidgetInventoryPayload, r: &str, l: &str) -> WidgetInteractionState {
        wfind(i, r, l).interaction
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
    fn chrome_switches_status_divider_and_acceleration_graph_probes() {
        let mut app = fixture::app(fixture::two_devices());
        let l = layout::compute(&app);
        let msg = paint::status(&app, l.status).message;
        let fig = &l.acceleration;
        let c0 = fig.chart.place(fig.curves[0][11].0, fig.curves[0][11].1);
        let c1 = fig.chart.place(fig.curves[1][11].0, fig.curves[1][11].1);
        let plot = fig.chart.plot;
        let div_r = format!("page/{}", split_pane::ROLE);
        let g_r = format!(
            "page/group/{}/{}/{}",
            chart::ROLE,
            chart::PLOT_ROLE,
            series::ROLE
        );
        const DIV: &str = "Divider between the pointing devices and their settings";
        let sw0 = Switch::PrimaryButton.label(0);
        let (in_p, out_p) = (
            (f64::from(plot.x + 3), f64::from(plot.y + 3)),
            (f64::from(plot.x - 3), f64::from(plot.y + 3)),
        );
        let a = run(
            &app,
            &[
                (rc(msg), "page/status-bar/text", app::RESTING_MESSAGE, false),
                (rc(l.switches[0].card.answers[0]), "", &sw0, true),
                (rc(l.split.grip), &div_r, DIV, true),
                (c0, &g_r, &fig.names[0], false),
                (c1, &g_r, &fig.names[1], false),
                (in_p, "", "", false),
                (out_p, "", "", false),
            ],
        );
        assert!(a[0].nodes[1].label == "Status bar");
        assert!(a[0].nodes[1].sources.contains(&app::STATUS_DEFINITION));
        let sw = a[1].nodes.last().unwrap();
        let files: Vec<_> = sw.sources.iter().map(|s| s.path()).collect();
        assert_eq!(sw.role, choice::ROLE);
        for f in [
            pf!("src/mouse/paint.rs"),
            pf!("src/mouse/layout.rs"),
            pf!("src/mouse/app.rs"),
        ] {
            assert!(files.iter().any(|p| p == f), "missing {f}");
        }
        let (n2, n4) = (&a[3].nodes[2], &a[3].nodes[4]);
        assert!(
            n2.label == "How the hand's speed becomes the pointer's"
                && n2.sources.contains(&chart::DRAW)
        );
        assert!(n2.sources.contains(&layout::DEFINITION) && n4.label.ends_with("(in force)"));
        assert!(n4.sources.contains(&series::DRAW) && n4.region.spans.len() > 1);
        assert!(!a[4].nodes[4].label.contains("in force"));
        assert!(a[5].nodes.last().unwrap().role == chart::PLOT_ROLE);
        assert!(a[6].nodes.last().unwrap().role == chart::ROLE);

        let inv = full(&app);
        let _ = wfind(&inv, "text", app::RESTING_MESSAGE);
        let div = wi(&inv, split_pane::ROLE, DIV);
        assert!(div.interactive && !div.supports_press && div.focused == Some(false));

        app.choose(Switch::Tap, 1);
        let unavail = Switch::Tap.unavailable();
        run(
            &app,
            &[(
                rc(paint::status(&app, l.status).message),
                "page/status-bar/text",
                &unavail,
                false,
            )],
        );
        let _ = wfind(&full(&app), "text", &unavail);
    }

    #[test]
    fn inventory_states_devices_speed_pad_empty_history_and_sizes() {
        let mut app = fixture::app(fixture::two_devices());
        let i0 = full(&app);
        assert_winv(&i0);
        for s in i0.nodes.iter().flat_map(|n| &n.sources) {
            let shared = seeddesk_app_drawing::source_location::in_shared_crate(s.file);
            assert!(
                (s.file.starts_with(pf!("src/mouse/")) || shared)
                    && !s.file.ends_with("/inspect.rs")
            );
        }
        assert_bounded_inventory_truncates(&i0, &super::inventory(&app, 6), 6);

        let (l0, l1) = (
            Switch::PrimaryButton.label(0),
            Switch::PrimaryButton.label(1),
        );
        let (left, right) = (wi(&i0, choice::ROLE, &l0), wi(&i0, choice::ROLE, &l1));
        assert!(left.checked == Some(true) && left.selected.is_none() && left.focused.is_none());
        assert!(
            right.checked == Some(false)
                && right.interactive
                && right.enabled
                && right.supports_press
        );
        let tap = wi(&i0, choice::ROLE, &Switch::Tap.label(1));
        assert!(tap.interactive && !tap.enabled && !tap.supports_press);
        let pad = wi(&i0, "canvas", "Practice area");
        assert!(!pad.interactive && !pad.supports_press);
        let sl = wi(&i0, "slider", &paint::speed_reading(&app));
        assert!(
            sl.enabled
                && !sl.supports_press
                && wi(&i0, "button", "Pointer speed: faster").supports_press
        );

        let (d0, d1) = (
            device_label(&app.inventory.devices[0]),
            device_label(&app.inventory.devices[1]),
        );
        assert_eq!(wi(&i0, "button", &d0).selected, Some(true));
        let b1 = wi(&i0, "button", &d1);
        assert!(b1.selected == Some(false) && b1.supports_press);

        app.choose(Switch::PrimaryButton, 1);
        app.step_speed(3);
        app.select(2);
        assert_eq!(wi(&full(&app), "button", &d1).selected, Some(true));
        app.select(1);
        let i2 = full(&app);
        assert!(wi(&i2, choice::ROLE, &l1).checked == Some(true));
        assert!(wi(&i2, choice::ROLE, &l0).checked == Some(false));
        let _ = wfind(&i2, "slider", "Pointer speed: 65%");

        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let imin = full(&app);
        for sw in Switch::ALL {
            for idx in 0..2 {
                let _ = wfind(&imin, choice::ROLE, &sw.label(idx));
            }
        }
        let _ = (
            wfind(&imin, "button", "Refresh"),
            wfind(&imin, "button", "Reset this device"),
        );
        // The pad is the last of the settings, which a window this low has to be scrolled to.
        app.scroll_settings(isize::MAX);
        let _ = wfind(&full(&app), "canvas", "Practice area");

        for name in [
            "Same mouse".into(),
            "Long mouse name ".repeat(12),
            "Mouse\n\twith spacing".into(),
        ] {
            let mut devs = fixture::many_devices(3);
            devs.devices
                .iter_mut()
                .for_each(|d| d.name.clone_from(&name));
            devs.devices[0].motion_observed = Some(false);
            let mut a = fixture::app(devs);
            assert_eq!(a.selected, Some(2));
            for sel in [2, 3] {
                a.select(sel);
                let (l, inv) = (layout::compute(&a), full(&a));
                let is_dev = |n: &&WidgetInventoryNode| n.sources.contains(&app::DEVICE_ACTION);
                let rows: Vec<_> = inv.nodes.iter().filter(is_dev).collect();
                assert_eq!(rows.len(), 2);
                for r in &l.rail.rows {
                    let (cx, cy) = rc(r.area);
                    let n = rows.iter().find(|n| n.region.contains(cx, cy)).unwrap();
                    assert_eq!(n.interaction.selected, Some(r.device == sel));
                }
                assert!(inv
                    .nodes
                    .iter()
                    .filter(|n| !is_dev(n))
                    .all(|n| n.interaction.selected.is_none()));
            }
        }

        let empty = full(&fixture::app(Inventory::default()));
        for lbl in [
            NOTHING_CONNECTED,
            NOTHING_CONNECTED_DETAIL,
            "Nothing is plugged in.",
        ] {
            let _ = wfind(&empty, "text", lbl);
        }
        assert!(
            !wi(&empty, "button", "Reset this device").enabled
                && wi(&empty, "button", "Refresh").enabled
        );

        let mut hist = fixture::two_devices();
        hist.history = true;
        (hist.devices[0].problem, hist.devices[0].forgettable) =
            (Some("Refused by the history.".into()), true);
        let hi = full(&fixture::app(hist));
        assert!(wi(&hi, "button", "Forget device history").enabled);
        assert!(wfind_opt(&hi, "", "Reset this device").is_none());

        let many = full(&fixture::app(fixture::many_devices(40)));
        assert!(many.nodes.len() <= MAX_INVENTORY_NODES && many.nodes_complete);
    }

    #[test]
    fn the_wheel_row_and_the_scrollbars_are_described() {
        let mut app = fixture::app(fixture::two_devices());
        app.set_wheel_scroll_factor(2.0);
        let all = full(&app);
        assert_winv(&all);
        let _ = wfind(&all, "label", "Wheel scroll amount: 200%");
        for answer in 0..model::WHEEL_ANSWERS {
            let state = wi(&all, choice::ROLE, &model::wheel_label(answer));
            assert!(state.enabled && state.supports_press);
            assert_eq!(state.checked, Some(answer == 3), "{answer}");
        }
        assert!(wfind_opt(&all, "scrollbar", "").is_none());

        let mut app = fixture::app(fixture::many_devices(40));
        app.resized(850, 622);
        let tight = full(&app);
        assert_winv(&tight);
        for label in ["Scroll the pointing devices", "Scroll the device settings"] {
            let bar = wi(&tight, "scrollbar", label);
            assert!(bar.interactive && bar.enabled && !bar.supports_press);
        }
    }

    #[test]
    fn disabled_touchpad_on_choice_and_keyboard_shortcut() {
        let mut st = fixture::two_devices();
        (
            st.devices[1].current.enabled,
            st.devices[1].configured.enabled,
        ) = (Some(false), Some(false));
        let sent = fixture::recording(st);
        let mut app = fixture::app_recording(&sent);
        let sym = 0xffc4;
        let press = seeddesk_app_widgets::keys::KeyPress::read(sym, None, Default::default());
        assert!(app.selected == Some(1) && !app.offers_enabled());
        let ct = app.command_table();
        let un = ct.matching(&press, sym).unwrap();
        assert!(un.name == crate::localization::text("Turn touchpad on") && !un.enabled);
        sent.forget();
        assert!(!app.run_table_command(un.action) && sent.take().is_empty());

        app.select(2);
        let i0 = full(&app);
        let (off, on) = (
            wi(&i0, choice::ROLE, &Touchpad::label(0)),
            wi(&i0, choice::ROLE, &Touchpad::label(1)),
        );
        assert!(
            off.checked == Some(true)
                && on.checked == Some(false)
                && on.enabled
                && on.supports_press
        );
        let l = layout::compute(&app);
        let (ax, ay) = rc(l.touchpad.answers[1]);
        assert!(
            l.target(ax, ay) == Some(Target::Enabled(true))
                && l.enabled(&app, Target::Enabled(true))
        );
        let act = app.command_table().matching(&press, sym).unwrap().action;
        sent.forget();
        assert!(app.run_table_command(act));
        let reqs = sent.take();
        assert!(reqs.len() == 1 && reqs[0]["settings"]["enabled"] == true);
        assert_eq!(
            wi(&full(&app), choice::ROLE, &Touchpad::label(1)).checked,
            Some(true)
        );
    }

    #[test]
    fn out_of_bounds_and_full_grid_sweep() {
        let app = fixture::app(fixture::two_devices());
        assert_oob(app.width, app.height, |x, y| payload(&app, x, y));
        let mut seen = 0;
        assert_grid((app.width, app.height), (11, 7), 0, false, |x, y| {
            let a = payload(&app, x, y)?;
            seen += 1;
            Some(a)
        });
        assert!(seen > 1_000, "only {seen} answers");
    }
}
