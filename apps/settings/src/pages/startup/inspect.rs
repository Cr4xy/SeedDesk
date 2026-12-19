use crate::pages::startup::{
    app::{self, App},
    layout, paint,
    widget::{
        build_id, Hierarchy, WidgetInspectionPayload, WidgetInteractionState, WidgetInventoryNode,
        WidgetInventoryPayload, WidgetNode, MAX_INVENTORY_NODES,
    },
};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_widgets::{choice, split_pane};

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    let area = Rect::new(0, 0, app.width, app.height);
    if !x.is_finite() || !y.is_finite() || !area.holds(x, y) {
        return None;
    }
    let mut hierarchy = Hierarchy::new();
    hierarchy.push_rect(
        crate::service_locale::text("Startup Applications"),
        "page",
        false,
        area,
        &[layout::DEFINITION, paint::DRAW],
    );
    let divider = split_pane::Described {
        first: "the startup entries",
        second: "the selected entry's details",
        placed: layout::LIST_SPLIT,
    };
    if layout::split(app).inspect(&mut hierarchy, divider, x, y) {
        return hierarchy.finish(x, y);
    }
    if !layout::retry_area(app).holds(x, y)
        && paint::status(app, layout::status_bar(app)).inspect(
            &mut hierarchy,
            x,
            y,
            &[layout::DEFINITION, app::STATUS_DEFINITION],
        )
    {
        return hierarchy.finish(x, y);
    }
    let detail = layout::detail_viewport(app);
    if let Some(control) = layout::controls(app)
        .into_iter()
        .find(|c| c.visible.holds(x, y))
    {
        hierarchy.push_rect(
            &control.label,
            control.target.role(),
            app.enabled(control.target),
            control.visible,
            &[layout::DEFINITION, paint::DRAW, app::ACTION],
        );
    } else if let Some(word) = layout::background_detail(app)
        .words
        .into_iter()
        .find(|word| word.area.intersect(detail).holds(x, y))
    {
        hierarchy.push_rect(
            &word.text,
            "text",
            false,
            word.area.intersect(detail),
            &[layout::DEFINITION, paint::DRAW],
        );
    } else if let Some((note, area)) = app
        .choice_note()
        .zip(layout::choice_note_area(app))
        .map(|((note, _), area)| (note, area.intersect(detail)))
        .filter(|(_, area)| area.holds(x, y))
    {
        hierarchy.push_rect(note, "status", false, area, &[paint::DRAW]);
    } else if let Some(row) = app
        .view
        .rows
        .get(app.selected)
        .filter(|_| app.selected_background.is_none())
    {
        let status = layout::detail_status_area(app);
        if status.holds(x, y) {
            hierarchy.push_rect(
                format!("{} {}", row.status, row.detail),
                "status",
                false,
                status,
                &[paint::DRAW],
            );
        }
    }
    hierarchy.finish(x, y)
}

fn inventory_node(
    node: WidgetNode,
    parent: Option<usize>,
    interaction: WidgetInteractionState,
) -> WidgetInventoryNode {
    WidgetInventoryNode {
        control_id: None,
        value: None,
        parent,
        label: node.label,
        role: node.role,
        interaction,
        sources: node.sources,
        region: node.region,
    }
}

fn push_last_at(
    nodes: &mut Vec<WidgetInventoryNode>,
    app: &App,
    (x, y): (f64, f64),
    role: Option<&str>,
    interaction: WidgetInteractionState,
) {
    if let Some(node) = payload(app, x, y)
        .and_then(|answer| answer.nodes.into_iter().last())
        .filter(|node| role.is_none_or(|wanted| node.role == wanted))
    {
        nodes.push(inventory_node(node, None, interaction));
    }
}

pub fn inventory(app: &App, max_nodes: u32) -> WidgetInventoryPayload {
    let mut nodes = Vec::new();
    push_last_at(
        &mut nodes,
        app,
        layout::split(app).grip.middle(),
        Some(split_pane::ROLE),
        split_pane::interaction(app.list_split.has_keys()).into(),
    );
    for control in layout::controls(app) {
        let enabled = app.enabled(control.target);
        let interaction = if control.target.is_mode() {
            // Checked exactly while it is the entry's own mode. Nothing on
            // this page gives these the keys.
            choice::interaction(app.chosen(control.target), enabled, None)
        } else if control.target == app::Target::DesktopTool {
            choice::interaction(app.desktop_tool(), enabled, None)
        } else {
            WidgetInteractionState {
                interactive: true,
                supports_press: enabled,
                enabled,
                ..Default::default()
            }
        };
        push_last_at(&mut nodes, app, control.visible.middle(), None, interaction);
    }
    let detail = layout::detail_viewport(app);
    let status = layout::detail_status_area(app);
    push_last_at(
        &mut nodes,
        app,
        (f64::from(status.x + 1), f64::from(status.y + 1)),
        Some("status"),
        WidgetInteractionState::default(),
    );
    if let Some(area) = layout::choice_note_area(app)
        .map(|area| area.intersect(detail))
        .filter(|area| !area.is_empty())
    {
        push_last_at(
            &mut nodes,
            app,
            (f64::from(area.x + 1), f64::from(area.y + 1)),
            Some("status"),
            WidgetInteractionState::default(),
        );
    }
    for word in layout::background_detail(app).words {
        let visible = word.area.intersect(detail);
        if !visible.is_empty() {
            push_last_at(
                &mut nodes,
                app,
                (f64::from(visible.x + 1), f64::from(visible.y + 1)),
                Some("text"),
                WidgetInteractionState::default(),
            );
        }
    }
    for area in paint::status(app, layout::status_bar(app)).areas() {
        let (x, y) = area.middle();
        let Some(answer) = payload(app, x, y) else {
            continue;
        };
        let mut parent = None;
        for node in answer.nodes.into_iter().skip(1) {
            let known = nodes.iter().position(|known: &WidgetInventoryNode| {
                known.parent == parent
                    && known.label == node.label
                    && known.role == node.role
                    && known.region == node.region
            });
            let at = known.unwrap_or_else(|| {
                nodes.push(inventory_node(
                    node,
                    parent,
                    WidgetInteractionState::default(),
                ));
                nodes.len() - 1
            });
            parent = Some(at);
        }
    }
    let total = nodes.len();
    nodes.truncate((max_nodes as usize).min(MAX_INVENTORY_NODES));
    WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: Some(total),
        nodes_complete: total == nodes.len(),
        nodes,
    }
}
