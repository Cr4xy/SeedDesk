//! Retained portal actions follow the shared archive; shape/correlation checks grant no source or
//! activation authority. Deserialization clears approvals until accepted current-source admission
//! restores them before click dispatch.
use super::*;
use crate::notification_portal::lifetime::{RetainedRecord, RetainedScope};

fn matching_archive<'a>(
    generation: &'a GenerationState,
    retained: &RetainedRecord,
) -> Option<&'a NotificationRecord> {
    let record = generation.notifications.items.iter().find(|record| {
        record.notification.key == *retained.key()
            && record.origin
                == NotificationOrigin::Portal {
                    revision: retained.revision(),
                }
    })?;
    // The displayed button and its retained typed target must describe the
    // same choice. A default action is deliberately absent from this list.
    if record.notification.actions.len() != retained.actions().buttons().len()
        || record
            .notification
            .actions
            .iter()
            .zip(retained.actions().buttons())
            .enumerate()
            .any(|(index, (shown, action))| {
                shown.key != super::portal_notification_delivery::button_key(index)
                    || shown.label != action.label()
            })
    {
        return None;
    }
    let (namespace, id) =
        notification_source_for_key(generation, retained.key())?.split_once(':')?;
    match (retained.scope(), namespace) {
        (RetainedScope::Registered(expected), "catalog")
        | (RetainedScope::Installed(expected), "desktop")
            if expected == id =>
        {
            Some(record)
        }
        _ => None,
    }
}

pub(super) fn validate(generation: &GenerationState) -> Result<()> {
    generation.portal_notifications.validate()?;
    for retained in generation.portal_notifications.records() {
        let Some(record) = matching_archive(generation, retained) else {
            bail!("retained portal notification has no matching archive revision and source");
        };
        if retained.withdrawn() == record.active {
            bail!("retained portal notification activity differs from its archive");
        }
    }
    Ok(())
}

/// Evicts missing metadata and deactivates withdrawn or policy-disabled records without launching
/// apps or sending legacy transport events; no-ops on unchanged archives and preserves shared
/// storage for unchanged snapshots.
pub(super) fn reconcile_archive(generation: &mut GenerationState) {
    if generation.portal_notifications.is_empty() {
        return;
    }
    // Take Rc handle to satisfy borrow checker against generation while preserving CoW sharing.
    let mut retained = std::mem::take(&mut generation.portal_notifications);
    retained.prune(|entry| matching_archive(generation, entry).is_some());
    let inactive = retained
        .records()
        .iter()
        .filter(|entry| {
            !entry.withdrawn()
                && matching_archive(generation, entry).is_some_and(|record| !record.active)
        })
        .map(|entry| (entry.scope().clone(), entry.id().to_owned()))
        .collect::<Vec<_>>();
    for (scope, id) in inactive {
        retained.withdraw(&scope, &id);
    }
    generation.portal_notifications = retained;
}

#[cfg(test)]
#[path = "portal_notification_state_tests.rs"]
mod tests;
