//! Inspection reads directly from crate::chooser::layout (same geometry used for paint and
//! hit-testing), appending panel nodes to the owning app's hierarchy and delegating browser
//! internals. Widget source locations live at their implementation sites rather than here.

use crate::chooser::layout::{
    Layout, FOOTER_DEFINITION, ITEMS_DEFINITION, PANEL_DEFINITION, REPLACEMENT_DEFINITION,
};
use crate::chooser::paint::{
    ANSWER_DRAW, FOOTER_DRAW, ITEMS_DRAW, NAME_DRAW, PANEL_DRAW, REPLACEMENT_DRAW, SOURCES_DRAW,
};
use crate::chooser::{Chooser, Item};
use crate::inspect::browser_nodes_in;
use crate::widget::{Hierarchy, WidgetSource};

const fn hit(def: WidgetSource, draw: WidgetSource, action: WidgetSource) -> [WidgetSource; 4] {
    [def, draw, Layout::HIT_TEST, action]
}

/// Appends the panel's hierarchy nodes (outermost first) at (x, y). Returns false for points on the
/// dimmed window behind the panel so the owning app can continue inspecting there.
pub fn nodes(chooser: &Chooser, hierarchy: &mut Hierarchy, x: f64, y: f64) -> bool {
    let browser = crate::layout::compute(&chooser.browser);
    nodes_in(chooser, &browser, hierarchy, x, y)
}

/// Like nodes, taking a precomputed browser layout so whole-window inspection computes layout once
/// instead of per point.
pub fn nodes_in(
    chooser: &Chooser,
    browser: &crate::layout::Layout,
    hierarchy: &mut Hierarchy,
    x: f64,
    y: f64,
) -> bool {
    let layout = chooser.layout();
    if !layout.panel.holds(x, y) {
        return false;
    }
    hierarchy.push_rect(
        format!(
            "{} — {}",
            chooser.heading(),
            chooser.browser.directory.display()
        ),
        "dialog",
        false,
        layout.panel,
        &[PANEL_DEFINITION, PANEL_DRAW, Layout::HIT_TEST],
    );

    if let Some(question) = &layout.replacement {
        chooser.with_replacement_spec(|spec| {
            crate::dialog::inspect(
                hierarchy,
                &question.frame,
                spec,
                x,
                y,
                &[REPLACEMENT_DEFINITION, REPLACEMENT_DRAW, Layout::HIT_TEST],
                &[REPLACEMENT_DRAW, Layout::HIT_TEST, Chooser::PRESS_ACTION],
            );
        });
        return true;
    }

    for (index, rect) in layout.sources.iter().enumerate() {
        if !rect.holds(x, y) {
            continue;
        }
        hierarchy.push_rect(
            chooser.source_label(index),
            "button",
            true,
            *rect,
            &[SOURCES_DRAW, Layout::HIT_TEST, Chooser::PRESS_ACTION],
        );
        return true;
    }

    if !layout.place_bar.thumb.is_empty() && layout.place_bar.track.holds(x, y) {
        hierarchy.push_rect(
            crate::localization::text("Scroll list"),
            "scrollbar",
            true,
            layout.place_bar.track,
            &hit(
                ITEMS_DEFINITION,
                crate::scrollbar::DRAW,
                Chooser::PRESS_ACTION,
            ),
        );
        return true;
    }
    for (rect, label, enabled) in [
        (
            layout.place_retry,
            crate::localization::text("Retry"),
            chooser.retry_enabled(),
        ),
        (
            layout.place_copy,
            crate::localization::text("Copy list status"),
            chooser.place_copy_enabled(),
        ),
    ] {
        if rect.holds(x, y) {
            hierarchy.push_rect(
                label,
                "button",
                enabled,
                rect,
                &hit(ITEMS_DEFINITION, ITEMS_DRAW, Chooser::PRESS_ACTION),
            );
            return true;
        }
    }
    if layout.place_status.holds(x, y) {
        if let Some(status) = chooser
            .place_state()
            .and_then(|state| state.status.as_ref())
        {
            hierarchy.push_rect(
                status,
                "text",
                false,
                layout.place_status,
                &[ITEMS_DEFINITION, ITEMS_DRAW],
            );
        }
        return true;
    }
    for (rect, index) in &layout.items {
        if !rect.holds(x, y) {
            continue;
        }
        let label = chooser
            .items()
            .get(*index)
            .map_or_else(String::new, |item: &Item| item.label.clone());
        hierarchy.push_rect(
            label,
            "row",
            chooser.item_available(*index),
            *rect,
            &hit(ITEMS_DEFINITION, ITEMS_DRAW, Chooser::PRESS_ACTION),
        );
        return true;
    }

    if layout.name.holds(x, y) {
        hierarchy.push_rect(
            if chooser.name.is_empty() {
                crate::localization::text("Name").to_owned()
            } else {
                chooser.name.text().to_owned()
            },
            "field",
            true,
            layout.name,
            &hit(FOOTER_DEFINITION, NAME_DRAW, Chooser::TYPING_ACTION),
        );
        return true;
    }

    if layout.answer.holds(x, y) {
        if let Some((name, within)) = chooser.answering_folder_words() {
            hierarchy.push_rect(
                within.map_or_else(|| name.clone(), |within| format!("{name} {within}")),
                "text",
                false,
                layout.answer,
                &[FOOTER_DEFINITION, ANSWER_DRAW],
            );
        }
        return true;
    }

    for (index, rect) in layout.filters.iter().enumerate() {
        if !rect.holds(x, y) {
            continue;
        }
        let label = chooser
            .filters()
            .get(index)
            .map_or_else(String::new, |filter| filter.label.clone());
        hierarchy.push_rect(
            label,
            crate::choice::ROLE,
            true,
            *rect,
            &[FOOTER_DRAW, Layout::HIT_TEST, Chooser::PRESS_ACTION],
        );
        return true;
    }

    for (rect, label) in [
        (layout.cancel, chooser.cancellation_label()),
        (layout.confirm, chooser.action_label()),
    ] {
        if rect.holds(x, y) {
            hierarchy.push_rect(
                label,
                "button",
                true,
                rect,
                &[FOOTER_DRAW, Layout::HIT_TEST, Chooser::PRESS_ACTION],
            );
            return true;
        }
    }

    if layout.browser.holds(x, y) {
        browser_nodes_in(&chooser.browser, browser, hierarchy, x, y);
    }
    true
}

/// Enumerate the active file panel using its last painted layout. Behind a
/// modal panel the owning app's controls cannot receive pointer input.
pub fn inventory<P: serde::Serialize>(
    chooser: &Chooser,
    max_nodes: u32,
    inspect: impl FnMut(f64, f64) -> Option<P>,
) -> seeddesk_app_ui::inventory::Inventory {
    let browser = crate::layout::compute(&chooser.browser);
    let mut answer = seeddesk_app_ui::inventory::collect(
        crate::widget::build_id(),
        max_nodes,
        inventory_points_in(chooser, &browser),
        inspect,
        crate::inspect::leaf_roles(&browser),
        |node| inventory_interaction_in(chooser, &browser, node),
    );
    attach_panel_identity(chooser, &mut answer);
    crate::inspect::attach_all_inventory_in(&chooser.browser, &browser, &mut answer, false);
    answer.bound();
    answer
}

/// The panel stays the same container while its directory label changes.
/// Window hosts that collect their own chrome attach this identity too, so
/// descendants remain bound to this panel rather than its displayed folder.
pub fn attach_panel_identity(
    chooser: &Chooser,
    answer: &mut seeddesk_app_ui::inventory::Inventory,
) {
    for node in &mut answer.nodes {
        if node.role == "dialog"
            && seeddesk_app_ui::inventory_is_rect!(node, chooser.layout().panel)
        {
            node.control_id = Some("file-chooser-panel".to_owned());
        }
    }
}

/// The roles whose insides are point-only evidence rather than more controls.
pub const INVENTORY_LEAF_ROLES: &[&str] = &["file", "image", "preview"];

/// Returns one representative probe point per drawn panel control. Dedicated chooser-window hosts
/// merge their own chrome points with these to enumerate the whole window in one forest.
#[must_use]
pub fn inventory_points(chooser: &Chooser) -> Vec<(f64, f64)> {
    inventory_points_in(chooser, &crate::layout::compute(&chooser.browser))
}

#[must_use]
pub fn inventory_points_in(chooser: &Chooser, browser: &crate::layout::Layout) -> Vec<(f64, f64)> {
    use seeddesk_app_ui::inventory_probe as probe;
    let layout = chooser.layout();
    let window = layout.window;
    let mut points = Vec::new();
    if let Some(question) = &layout.replacement {
        for area in question.frame.areas() {
            probe!(&mut points, window, area);
        }
    } else {
        probe!(
            &mut points,
            window,
            layout.panel,
            layout.title,
            layout.when_empty,
            layout.name_label,
            layout.name,
            layout.answer_label,
            layout.answer,
            layout.cancel,
            layout.confirm,
            layout.place_status,
            layout.place_retry,
            layout.place_copy
        );
        for area in layout.sources.iter().chain(&layout.filters) {
            probe!(&mut points, window, *area);
        }
        if !layout.place_bar.thumb.is_empty() {
            probe!(
                &mut points,
                window,
                layout.place_bar.track,
                layout.place_bar.thumb
            );
        }
        for (area, _) in &layout.items {
            probe!(&mut points, window, *area);
        }
        if chooser.showing_place().is_none() {
            // Filter to panel bounds because an unlaid-out newly opened browser may still span the
            // host window.
            points.extend(
                crate::inspect::inventory_points_in(&chooser.browser, browser)
                    .into_iter()
                    .filter(|&(x, y)| layout.panel.holds(x, y)),
            );
        }
    }
    points
}

#[must_use]
pub fn inventory_interaction(
    chooser: &Chooser,
    node: &seeddesk_app_ui::inventory::PointNode,
) -> seeddesk_app_ui::inventory::Interaction {
    inventory_interaction_in(chooser, &crate::layout::compute(&chooser.browser), node)
}

#[must_use]
pub fn inventory_interaction_in(
    chooser: &Chooser,
    browser: &crate::layout::Layout,
    node: &seeddesk_app_ui::inventory::PointNode,
) -> seeddesk_app_ui::inventory::Interaction {
    use seeddesk_app_ui::inventory_is_rect as is_rect;
    let layout = chooser.layout();
    let mut state = crate::inspect::inventory_interaction_in(&chooser.browser, browser, node);
    if is_rect!(node, layout.name) && state.interactive {
        state.focused = Some(chooser.naming());
    }
    for (index, area) in layout.filters.iter().enumerate() {
        if is_rect!(node, *area) && state.interactive {
            state.checked = Some(index == chooser.active_filter());
        }
    }
    for (index, area) in layout.sources.iter().enumerate() {
        if is_rect!(node, *area) && state.interactive {
            state.selected = Some(chooser.showing_place() == index.checked_sub(1));
        }
    }
    for (area, index) in &layout.items {
        if is_rect!(node, *area) && state.interactive {
            state.selected = Some(chooser.selected_item() == Some(*index));
            state.enabled(chooser.item_available(*index));
        }
    }
    if is_rect!(node, layout.place_retry) {
        state.enabled(chooser.retry_enabled());
        state.focused = Some(chooser.retry_focused);
    }
    if is_rect!(node, layout.place_copy) {
        state.enabled(chooser.place_copy_enabled());
    }
    if let Some(question) = &layout.replacement {
        if let Some(focused) = chooser.question_focused() {
            for (index, area) in question.frame.buttons.iter().enumerate() {
                if is_rect!(node, *area) && state.interactive {
                    state.focused = Some(index == focused);
                }
            }
        }
    }
    if layout.replacement.is_none() && is_rect!(node, layout.confirm) && state.interactive {
        state.enabled(chooser.confirm_enabled());
    }
    state
}
