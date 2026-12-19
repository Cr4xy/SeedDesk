//! Translates page JSON inspection answers (preserving per-page vocabulary) into window coordinates
//! under the page box, rewriting only regions and window state.
//! Hoists page window state (modals, foreground work) to the window root because the compositor
//! reads window state only from a window's root.

use crate::localization::{message, text as t};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::widget::{
    WidgetInteractionState, WidgetInventoryNode, WidgetInventoryPayload, WidgetRegion,
    MAX_INVENTORY_NODES,
};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::split_pane;
use serde_json::Value;

use super::layout::{self, Line, Target};
use super::paint::DRAW;
use super::search::Hit;
use super::{Focus, Shell, ACTION};
use crate::page::entry;
use seeddesk_app_drawing::widget::{build_id, Hierarchy, WidgetSource};

const WINDOW: &str = "settings-window";

/// The most levels one answer may hold; the compositor refuses more.
const MAX_LEVELS: usize = 24;

pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

fn window_sources() -> [WidgetSource; 2] {
    [layout::DEFINITION, DRAW]
}

/// Layout, draw, hit-test, and action sources for window controls.
/// Point at... and the inventory must report identical sources and regions so pointer hits match
/// inventory entries.
fn control_sources() -> [WidgetSource; 4] {
    [layout::DEFINITION, DRAW, HIT_TEST, ACTION]
}

fn search_words() -> find_bar::BoxWords<'static> {
    find_bar::BoxWords {
        label: t("Find a setting"),
        placed: layout::DEFINITION,
        action: ACTION,
    }
}

/// What of a control of the sidebar is in view: a row scrolled partly out of
/// the list is only the part of it still in the list.
fn visible_area(shell: &Shell, target: Target) -> Option<Rect> {
    let area = layout::area_of(shell, target)?;
    let area = match target {
        Target::Page(_) | Target::Group(_) | Target::Hit(_) => area.intersect(layout::list(shell)),
        Target::Search | Target::Scrollbar | Target::ClearSearch => area,
    };
    (!area.is_empty()).then_some(area)
}

fn target_label(shell: &Shell, target: Target) -> (String, &'static str) {
    match target {
        Target::Search => (search_words().label(&shell.search), "text-field"),
        Target::Scrollbar => (t("Scroll the list of pages").into(), "scrollbar"),
        Target::ClearSearch => (
            seeddesk_app_services::localization::text(find_bar::CLEAR_LABEL).into(),
            "button",
        ),
        Target::Group(group) => (group.label().into(), "tree-item"),
        Target::Page(page) => (entry(page).display_title().into(), "tree-item"),
        Target::Hit(hit) => match hit {
            Hit::Page(page) => (entry(page).display_title().into(), "search_result"),
            Hit::Setting(page, setting) => (
                message(
                    "search-result",
                    &[
                        ("setting", t(setting)),
                        ("page", entry(page).display_title()),
                    ],
                ),
                "search_result",
            ),
        },
    }
}

fn divider_words(shell: &Shell) -> String {
    message(
        "divider-page",
        &[("page", entry(shell.selected).display_title())],
    )
}

fn divider(page: &str) -> split_pane::Described<'_> {
    split_pane::Described {
        first: t("the sidebar"),
        second: page,
        placed: layout::SIDEBAR_SPLIT,
    }
}

/// Answer one **Point at...** query in window coordinates.
pub fn payload(shell: &mut Shell, x: f64, y: f64) -> Option<Value> {
    let window = Rect::new(0, 0, shell.width, shell.height);
    if !window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        t("Settings window"),
        "window",
        false,
        window,
        &window_sources(),
    );
    if let Some(question) = shell.leaving.question() {
        question.inspect(&mut nodes, x, y);
        return serde_json::to_value(nodes.finish(x, y)?).ok();
    }
    // The divider's grip reaches over the edges of the sidebar, the heading
    // and the page, and a point on it is on the divider.
    let page_words = divider_words(shell);
    if layout::split(shell).inspect(&mut nodes, divider(&page_words), x, y) {
        return serde_json::to_value(nodes.finish(x, y)?).ok();
    }
    let page = layout::page(shell);
    if page.holds(x, y) {
        nodes.push_rect(
            message(
                "page-label",
                &[("page", entry(shell.selected).display_title())],
            ),
            "page",
            false,
            page,
            &window_sources(),
        );
        let mut answer = serde_json::to_value(nodes.finish(x, y)?).ok()?;
        let inner = shell
            .current()
            .and_then(|current| current.inspect(x - f64::from(page.x), y - f64::from(page.y)));
        if let Some(inner) = inner {
            let levels = answer.get_mut("nodes")?.as_array_mut()?;
            let room = MAX_LEVELS.saturating_sub(levels.len());
            for mut node in inner
                .get("nodes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .take(room)
            {
                translate_region(&mut node, page.x, page.y);
                levels.push(node);
            }
        }
        return Some(answer);
    }
    let heading = layout::heading(shell);
    if heading.holds(x, y) {
        nodes.push_rect(
            message(
                "heading-label",
                &[("page", entry(shell.selected).display_title())],
            ),
            "heading-1",
            false,
            heading,
            &window_sources(),
        );
        return serde_json::to_value(nodes.finish(x, y)?).ok();
    }
    let sidebar = layout::sidebar(shell);
    if sidebar.holds(x, y) {
        nodes.push_rect(
            t("Settings sidebar"),
            "navigation",
            false,
            sidebar,
            &window_sources(),
        );
        if !shell.searching()
            && shell.tree.inspect(
                &mut nodes,
                &layout::tree_layout(shell),
                t("Settings pages"),
                x,
                y,
            )
        {
            return serde_json::to_value(nodes.finish(x, y)?).ok();
        }
        let words = search_words();
        let searched = find_bar::inspect_box(
            &mut nodes,
            &layout::search_parts(shell),
            &shell.search,
            &words,
            x,
            y,
        );
        if let Some(target) = layout::target_at(shell, x, y).filter(|_| !searched) {
            if let Some(area) = visible_area(shell, target) {
                let (label, role) = target_label(shell, target);
                nodes.push_rect(label, role, true, area, &control_sources());
            }
        }
    }
    serde_json::to_value(nodes.finish(x, y)?).ok()
}

pub(crate) use seeddesk_settings_ui::inspect::translate_region;

fn interaction(
    enabled: bool,
    focused: Option<bool>,
    selected: Option<bool>,
) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: true,
        focused,
        checked: None,
        selected,
        expanded: None,
    }
}

fn passive() -> WidgetInteractionState {
    WidgetInteractionState::default()
}

/// The window's own nodes, outermost first: the window, the sidebar and its
/// controls, the heading and the page's box. Answers them with the index of
/// the page's box, under which the page's own nodes hang.
fn own_nodes(shell: &Shell) -> (Vec<WidgetInventoryNode>, usize) {
    let mut nodes = Vec::new();
    let push = |nodes: &mut Vec<WidgetInventoryNode>,
                parent: Option<usize>,
                control_id: Option<String>,
                label: String,
                role: &'static str,
                interaction: WidgetInteractionState,
                area: Rect| {
        nodes.push(WidgetInventoryNode {
            control_id,
            value: None,
            parent,
            label,
            role,
            interaction,
            sources: window_sources().to_vec(),
            region: WidgetRegion::logical(area),
        });
        nodes.len() - 1
    };
    let window = push(
        &mut nodes,
        None,
        Some(WINDOW.into()),
        t("Settings window").into(),
        "window",
        passive(),
        Rect::new(0, 0, shell.width, shell.height),
    );
    let sidebar = push(
        &mut nodes,
        Some(window),
        None,
        t("Settings sidebar").into(),
        "navigation",
        passive(),
        layout::sidebar(shell),
    );
    let search = push(
        &mut nodes,
        Some(sidebar),
        // A control ID is unique across the whole window, and a page's form
        // names its own rows freely: the window's own controls carry its name.
        Some("settings-search".into()),
        search_words().label(&shell.search),
        "text-field",
        interaction(
            true,
            Some(shell.focus == Focus::Search && shell.keyboard),
            None,
        ),
        layout::search_box(shell),
    );
    nodes[search].sources = search_words().sources().to_vec();
    // Its text and selection, as every shared field states them, so a reader
    // can type into it knowing where the text goes.
    nodes[search].value = shell.search.inventory_value();
    if let Some(clear) = layout::clear_search(shell) {
        let clear = push(
            &mut nodes,
            Some(sidebar),
            Some("settings-clear-search".into()),
            seeddesk_app_services::localization::text(find_bar::CLEAR_LABEL).into(),
            "button",
            interaction(true, None, None),
            clear,
        );
        nodes[clear].sources = search_words().sources().to_vec();
    }
    let list = if shell.searching() {
        layout::list(shell)
    } else {
        // The shared tree paints and points within this inset view. Inventory
        // must expose the same visible part of a partly scrolled row.
        layout::tree_layout(shell).view
    };
    for placed in layout::placed(shell) {
        let visible = placed.area.intersect(list);
        if visible.is_empty() {
            continue;
        }
        let (control_id, target) = match placed.line {
            Line::Page(page) => (format!("page-{page:?}").to_lowercase(), Target::Page(page)),
            Line::Hit(index, hit) => (format!("result-{index}"), Target::Hit(hit)),
            Line::Heading(group) => (
                format!("group-{group:?}").to_lowercase(),
                Target::Group(group),
            ),
            Line::Nothing => {
                push(
                    &mut nodes,
                    Some(sidebar),
                    None,
                    t("No setting matches").into(),
                    "text",
                    passive(),
                    visible,
                );
                continue;
            }
        };
        let (label, role) = target_label(shell, target);
        let selected = match target {
            Target::Page(page) => Some(page == shell.selected),
            Target::Hit(hit) => {
                Some(shell.highlighted.and_then(|at| shell.hits.get(at)) == Some(&hit))
            }
            _ => None,
        };
        let row = push(
            &mut nodes,
            Some(sidebar),
            Some(control_id),
            label,
            role,
            interaction(true, None, selected),
            visible,
        );
        if !shell.searching() {
            let id = match target {
                Target::Page(p) => Some(super::Navigation::Page(p)),
                Target::Group(g) => Some(super::Navigation::Group(g)),
                _ => None,
            };
            if let Some(id) = id {
                nodes[row].sources = seeddesk_app_widgets::tree::SOURCES.to_vec();
                nodes[row].interaction = shell.tree.interaction(&id);
            }
        } else {
            nodes[row].sources = control_sources().to_vec();
        }
    }
    // The divider beside the sidebar, exactly as **Point at...** answers for
    // the middle of its grip.
    let split = layout::split(shell);
    let page_words = divider_words(shell);
    let (x, y) = (
        f64::from(split.grip.centre_x()),
        f64::from(split.grip.centre_y()),
    );
    let mut answer = Hierarchy::new();
    if split.inspect(&mut answer, divider(&page_words), x, y) {
        if let Some(node) = answer
            .finish(x, y)
            .and_then(|answer| answer.nodes.into_iter().next())
        {
            nodes.push(WidgetInventoryNode {
                control_id: Some("settings-sidebar-divider".into()),
                value: None,
                parent: Some(window),
                label: node.label,
                role: node.role,
                interaction: seeddesk_app_widgets::split_pane::interaction(
                    shell.sidebar_split.has_keys(),
                )
                .into(),
                sources: node.sources,
                region: node.region,
            });
        }
    }
    let (title, _) = shell.heading();
    push(
        &mut nodes,
        Some(window),
        None,
        message("heading-label", &[("page", title)]),
        "heading-1",
        passive(),
        layout::heading(shell),
    );
    let page = push(
        &mut nodes,
        Some(window),
        None,
        message("page-label", &[("page", title)]),
        "page",
        passive(),
        layout::page(shell),
    );
    (nodes, page)
}

pub fn inventory(shell: &mut Shell, max_nodes: u32) -> Option<Value> {
    if let Some(question) = shell.leaving.question() {
        let mut points = vec![(1.0, 1.0)];
        if let Some(placed) = question.placed() {
            points.extend(
                placed
                    .areas()
                    .map(|area| (f64::from(area.centre_x()), f64::from(area.centre_y()))),
            );
        }
        let mut inventory = seeddesk_app_ui::inventory::collect(
            build_id(),
            max_nodes,
            points,
            |x, y| payload(shell, x, y),
            &["button"],
            |node| node.interaction(),
        );
        for node in &mut inventory.nodes {
            if node.role == "window" {
                node.control_id = Some(WINDOW.into());
                node.value = Some(seeddesk_app_ui::inventory::Value::scope(
                    Some(seeddesk_app_ui::inventory::ModalState {
                        identity: "settings-close".into(),
                        title: t("Save changes?").into(),
                    }),
                    None,
                ));
            }
        }
        return serde_json::to_value(inventory).ok();
    }
    let limit = usize::try_from(max_nodes)
        .unwrap_or(usize::MAX)
        .min(MAX_INVENTORY_NODES);
    let (own, page_index) = own_nodes(shell);
    let page = layout::page(shell);
    let own_count = own.len();
    let mut answer = serde_json::to_value(WidgetInventoryPayload {
        build_id: build_id(),
        nodes_total: None,
        nodes_complete: false,
        nodes: own,
    })
    .ok()?;
    let room = limit.saturating_sub(own_count);
    let opened = shell.current_ref().is_some();
    let inner = shell
        .current()
        .and_then(|current| current.inventory(u32::try_from(room).unwrap_or(u32::MAX)));
    let (page_total, page_complete, page_nodes) = match &inner {
        Some(inner) => (
            inner.get("nodes_total").and_then(Value::as_u64),
            inner
                .get("nodes_complete")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            inner
                .get("nodes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        ),
        // A page not opened yet has nothing in it, and says so completely.
        None if !opened => (Some(0), true, Vec::new()),
        // Unknown count (None) required when incomplete; compositor refuses Some(0) with
        // complete=false.
        None => (None, false, Vec::new()),
    };
    let nodes = answer.get_mut("nodes")?.as_array_mut()?;
    nodes.truncate(limit);
    let kept_own = nodes.len();
    let mut kept_page = 0;
    let mut window_state = None;
    for mut node in page_nodes.into_iter().take(limit.saturating_sub(kept_own)) {
        translate_region(&mut node, page.x, page.y);
        let root = node.get("parent").and_then(Value::as_u64).is_none();
        if root && node["value"]["kind"] == "scope" {
            window_state = node.as_object_mut().and_then(|node| node.remove("value"));
        }
        let parent = node
            .get("parent")
            .and_then(Value::as_u64)
            .map_or(page_index as u64, |parent| parent + own_count as u64);
        node["parent"] = Value::from(parent);
        nodes.push(node);
        kept_page += 1;
    }
    if let (Some(state), Some(window)) = (window_state, nodes.first_mut()) {
        window["value"] = state;
    }
    let total = page_total.map(|total| total + own_count as u64);
    let complete = kept_own == own_count
        && page_complete
        && total.is_some_and(|total| total == (kept_own + kept_page) as u64);
    answer["nodes_total"] = total.map_or(Value::Null, Value::from);
    answer["nodes_complete"] = Value::from(complete);
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::translate_region;
    use serde_json::json;

    #[test]
    fn a_page_region_moves_by_whole_logical_pixels_on_the_scene_grid() {
        let mut node = json!({
            "region": {"spans": [{"rectangle": {"x": 1024, "y": 2048, "width": 10, "height": 10}, "coverage": 255}]}
        });
        translate_region(&mut node, 3, 4);
        assert_eq!(node["region"]["spans"][0]["rectangle"]["x"], 4 * 1024);
        assert_eq!(node["region"]["spans"][0]["rectangle"]["y"], 6 * 1024);
        assert_eq!(node["region"]["spans"][0]["rectangle"]["width"], 10);
    }
}
