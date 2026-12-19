//! Browser presentation adapters for the one shared Explorer catalog.
pub use seeddesk_app_file_listing::diagnostics::*;
pub fn view_label(view: crate::views::View) -> &'static str {
    text(match view {
        crate::views::View::List => "List",
        crate::views::View::Preview => "Previews",
        crate::views::View::Grid => "Grid",
    })
}
pub(crate) fn view_description_key(view: crate::views::View) -> &'static str {
    match view {
        crate::views::View::List => "view.list.description",
        crate::views::View::Preview => "view.preview.description",
        crate::views::View::Grid => "view.grid.description",
    }
}
pub fn view_description(view: crate::views::View) -> &'static str {
    text(view_description_key(view))
}
pub fn archive_room_label(text: &crate::text::Text) -> &'static str {
    ["Compress", "Extract", "Archive"]
        .map(self::text)
        .into_iter()
        .max_by_key(|label| text.measure(label, crate::theme::text_size()))
        .expect("archive labels")
}

pub(crate) fn key(key: &'static str) -> crate::regional::OwnedMessage {
    owned(key, &[])
}

pub fn removal_label(action: crate::removable_devices_protocol::Removal) -> &'static str {
    text(removal_key(action))
}
pub fn activity_key(activity: crate::removable_devices_protocol::Activity) -> &'static str {
    use crate::removable_devices_protocol::Activity;
    match activity {
        Activity::Mounting => "Mounting {name}…",
        Activity::Unmounting => "Unmounting {name}…",
        Activity::Unlocking => "Unlocking {name}…",
        Activity::Locking => "Locking {name}…",
        Activity::Ejecting => "Ejecting {name}…",
        Activity::PoweringOff => "Preparing {name} for removal…",
        Activity::Disconnecting => "Disconnecting {name}…",
    }
}
pub fn removal_key(action: crate::removable_devices_protocol::Removal) -> &'static str {
    use crate::removable_devices_protocol::Removal;
    match action {
        Removal::Unmount => "Unmount",
        Removal::Lock => "Lock",
        Removal::Eject => "Eject",
        Removal::SafelyRemove => "Safely Remove",
        Removal::Disconnect => "Disconnect",
    }
}

pub fn removal_presentation(plan: &crate::removable_devices_protocol::RemovalPlan) -> Presented {
    if let Some(refusal) = &plan.refusal {
        return refusal.clone().into();
    }
    let mut parts = Vec::new();
    for (key, names) in [
        ("removal.unmounting.summary", &plan.unmounting),
        ("removal.locking.summary", &plan.locking),
        ("removal.affected.summary", &plan.also_affected),
    ] {
        if !names.is_empty() {
            parts.push(counted(key, names.len(), &[]));
        }
    }
    if plan.powers_off {
        parts.push(key("removal.power.summary"));
    }
    let message = parts
        .into_iter()
        .reduce(|source, next| {
            key("removal.join")
                .with_message_argument("source", source)
                .with_message_argument("next", next)
        })
        .unwrap_or_else(|| key("removal.idle.summary"));
    let detail = std::iter::once(plan.drive_title.as_str())
        .chain(plan.unmounting.iter().map(String::as_str))
        .chain(plan.locking.iter().map(String::as_str))
        .chain(plan.also_affected.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    Presented::with_detail(message.clone(), detail)
}
