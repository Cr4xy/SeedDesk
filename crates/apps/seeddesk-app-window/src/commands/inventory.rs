//! Retain app facts when its command buttons acquire the shared provider.
use super::Overlay;
use crate::{
    geom::Rect,
    shell::{Application, Desk, WindowId},
};
use seeddesk_app_ui::inventory::InventoryAnswer;

/// The command sheet covers the app; a toolbar augments its ordinary facts.
pub(crate) fn for_window<A: Application>(
    app: &mut A,
    desk: &Desk<A>,
    window: WindowId,
    overlay: &Overlay,
    size: (i32, i32),
    max_nodes: u32,
) -> Option<serde_json::Value> {
    let _appearance = desk.card_appearance(window);
    let table = super::for_window(app, window);
    if overlay.mode.is_some() {
        return serde_json::to_value(overlay.inventory(
            &table,
            Rect::new(0, 0, size.0, size.1),
            max_nodes,
        ))
        .ok();
    }
    if let Some(area) = app.command_toolbar(window) {
        return overlay.toolbar_inventory(
            app.inventory(desk, window, max_nodes),
            &table,
            area,
            max_nodes,
        );
    }
    let answer = app.inventory(desk, window, max_nodes);
    answer
        .is_available()
        .then(|| serde_json::to_value(answer).ok())
        .flatten()
}

/// Reconfirmation uses the same visible command controls as the inventory.
pub(crate) fn inspect_window<A: Application>(
    app: &mut A,
    desk: &Desk<A>,
    window: WindowId,
    overlay: &Overlay,
    size: (i32, i32),
    x: f64,
    y: f64,
) -> Option<serde_json::Value> {
    let _appearance = desk.card_appearance(window);
    let table = super::for_window(app, window);
    if overlay.mode.is_some() {
        return overlay
            .inspect(&table, Rect::new(0, 0, size.0, size.1), x, y)
            .and_then(|answer| serde_json::to_value(answer).ok());
    }
    if let Some(answer) = app.inspect_foreground(desk, window, x, y) {
        return serde_json::to_value(answer).ok();
    }
    if let Some(answer) = app
        .command_toolbar(window)
        .and_then(|area| overlay.inspect_toolbar(&table, area, x, y))
    {
        return serde_json::to_value(answer).ok();
    }
    app.inspect(desk, window, x, y)
        .and_then(|answer| serde_json::to_value(answer).ok())
}
