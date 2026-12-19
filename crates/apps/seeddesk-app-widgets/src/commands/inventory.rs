//! Merge command facts with the app-provided facts without a window dependency.
use seeddesk_app_ui::inventory::{self, Interaction, Inventory, InventoryAnswer};
pub(super) fn compose(
    base: impl InventoryAnswer,
    mut extra: Inventory,
    max_nodes: u32,
) -> Option<serde_json::Value> {
    let base = if base.is_available() {
        Some(serde_json::to_value(base).ok()?)
    } else {
        None
    };
    if let Some(nodes) = base.as_ref().and_then(|base| base["nodes"].as_array()) {
        for node in &mut extra.nodes {
            let region = serde_json::to_value(&node.region).ok()?;
            let Some(previous) = nodes.iter().find(|old| {
                old["region"] == region && old["role"] == node.role && old["label"] == node.label
            }) else {
                continue;
            };
            if let Ok(facts) =
                serde_json::from_value::<Interaction>(previous["interaction"].clone())
            {
                // Availability and press support come from the current command.
                // The app knows whether its menu is expanded or its control has focus.
                node.interaction.focused = facts.focused.or(node.interaction.focused);
                node.interaction.checked = node.interaction.checked.or(facts.checked);
                node.interaction.selected = facts.selected.or(node.interaction.selected);
                node.interaction.expanded = facts.expanded.or(node.interaction.expanded);
            }
            node.control_id = previous["control_id"].as_str().map(str::to_owned);
            node.value = serde_json::from_value(previous["value"].clone()).ok();
        }
    }
    inventory::merge(base, extra, max_nodes)
}

#[cfg(test)]
mod tests {
    use crate::{
        commands::{Command, Overlay, Shortcut, Table, ToolbarArea},
        geom::Rect,
        icon::Common,
    };

    #[test]
    fn command_inspection_keeps_plain_names_and_app_menu_facts_with_current_availability() {
        let mut table = Table::new([Command::new(1, "Actions", Common::Grip)
            .shortcut(Shortcut::letter('a').alt())
            .toolbar()]);
        let overlay = Overlay::new().unwrap();
        let area = ToolbarArea {
            area: Rect::new(0, 0, 160, 32),
            icons_only: false,
        };
        let mut base = overlay
            .toolbar_inventory(None::<serde_json::Value>, &table, area, 100)
            .unwrap();
        let node = base["nodes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|node| node["role"] == "button")
            .unwrap();
        assert_eq!(node["label"], "Actions");
        node["interaction"]["expanded"] = true.into();
        node["interaction"]["focused"] = false.into();
        node["interaction"]["checked"] = false.into();
        node["interaction"]["selected"] = true.into();
        node["control_id"] = "actions".into();
        table.commands[0].enabled = false;
        table.commands[0].checked = true;
        let merged = overlay
            .toolbar_inventory(Some(base), &table, area, 100)
            .unwrap();
        let node = merged["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["role"] == "button")
            .unwrap();
        assert_eq!(node["label"], "Actions");
        assert_eq!(node["interaction"]["enabled"], false);
        assert_eq!(node["interaction"]["supports_press"], false);
        assert_eq!(node["interaction"]["expanded"], true);
        assert_eq!(node["interaction"]["focused"], false);
        assert_eq!(node["interaction"]["checked"], true);
        assert_eq!(node["interaction"]["selected"], true);
        assert_eq!(node["control_id"], "actions");
        assert_eq!(table.get(1).unwrap().tooltip(), "Actions (Alt+A)");
    }
}
