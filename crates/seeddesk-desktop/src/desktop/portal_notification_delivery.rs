//! Commits pre-authenticated portal content without doing auth, IO, or granting intent; callers
//! must verify live proof before entry. Staging precedes presentation so budget rejections leave no
//! partial record or popup.
use super::*;
use crate::notification_portal::{
    admission::AdmittedSource, lifetime::RetainedScope, Notification, PortalIcon, Priority,
};
use anyhow::ensure;

#[derive(Debug)]
pub(super) struct Delivery {
    #[cfg(test)]
    pub(super) retained: Option<crate::notification_portal::lifetime::Upsert>,
    /// Only genuine displaced legacy records need a numeric transport close.
    pub(super) retired: Vec<notifications::NotificationKey>,
}

fn preference_source(scope: &RetainedScope) -> Result<String> {
    scope.validate()?;
    let source = match scope {
        RetainedScope::Registered(id) => format!("catalog:{id}"),
        RetainedScope::Installed(id) => format!("desktop:{id}"),
    };
    ensure!(
        valid_notification_source(&source),
        "invalid portal policy source"
    );
    Ok(source)
}

/// The indices are presentation addresses only. Equal action names with
/// distinct typed targets remain separate buttons in the retained model.
pub(super) fn button_key(index: usize) -> String {
    format!("portal-button-{index}")
}

fn publication(
    key: notifications::NotificationKey,
    label: &str,
    notification: &Notification,
) -> notifications::PublishedNotification {
    let presentation = notification.presentation();
    notifications::PublishedNotification {
        key,
        // This label comes from the current trusted catalog. It is displayed
        // only; authenticated source/scope never comes back from this field.
        app_name: label
            .chars()
            .take(notifications::MAX_APP_NAME_CHARS)
            .filter(|ch| !ch.is_control())
            .collect(),
        desktop_entry: None,
        summary: presentation.title().to_owned(),
        body: presentation.body().to_owned(),
        urgency: match presentation.priority() {
            Priority::Low => 0,
            Priority::Normal | Priority::High => 1,
            Priority::Urgent => 2,
        },
        icon: match presentation.icon() {
            Some(PortalIcon::Pixels {
                width,
                height,
                pixels,
            }) => Some(notifications::NotificationIcon {
                width: *width,
                height: *height,
                pixels: pixels.clone(),
            }),
            // Themed icons stay inert here; theme resolution must happen off this dispatch path
            // without IO.
            Some(PortalIcon::Themed(_)) | None => None,
        },
        actions: notification
            .actions()
            .buttons()
            .iter()
            .enumerate()
            .map(|(index, button)| notifications::NotificationAction {
                key: button_key(index),
                label: button.label().to_owned(),
            })
            .collect(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn add(
    generation: &mut GenerationState,
    persistent: &PersistentState,
    admitted: AdmittedSource,
    notification: Notification,
    trusted_label: &str,
    archive_instance: &str,
    output: usize,
    popup_suppressed: bool,
) -> Result<Delivery> {
    notification.validate()?;
    admitted.binding.validate()?;
    admitted.route.validate()?;
    ensure!(
        admitted.binding.matches_scope(&admitted.scope),
        "portal activation binding belongs to another source"
    );
    let source = preference_source(&admitted.scope)?;
    let existing = generation
        .portal_notifications
        .lookup_id(&admitted.scope, notification.id());
    if persistent.notification_preferences.get(&source) == Some(&NotificationMode::Off) {
        // Off admits no new history, targets, serial or revision. Old history
        // stays as read/inactive; changing Off later cannot replay it.
        if let Some((key, revision)) = existing.map(|entry| (entry.key().clone(), entry.revision()))
        {
            withdraw_portal_notification(generation, &key, revision);
            if let Some(record) = generation.notifications.items.iter_mut().find(|record| {
                record.notification.key == key
                    && record.origin == (NotificationOrigin::Portal { revision })
            }) {
                record.unread = false;
            }
            generation
                .portal_notifications
                .withdraw(&admitted.scope, notification.id());
        }
        return Ok(Delivery {
            #[cfg(test)]
            retained: None,
            retired: Vec::new(),
        });
    }
    let key = match existing {
        Some(record) => record.key().clone(),
        None => generation.portal_notifications.next_key(archive_instance)?,
    };
    let replacing = existing.is_some();
    ensure!(
        replacing
            || !generation
                .notifications
                .items
                .iter()
                .any(|record| record.notification.key == key),
        "new portal notification collides with an existing archive key"
    );
    let mut retained = generation.portal_notifications.clone();
    // Use the archive's actual oldest-first eviction before charging retained
    // targets. This is a candidate only: failed admission leaves both intact.
    if !replacing && generation.notifications.items.len() == MAX_NOTIFICATION_HISTORY {
        if let Some(oldest) = generation.notifications.items.last() {
            retained.prune(|entry| entry.key() != &oldest.notification.key);
        }
    }
    let upsert = retained.upsert(
        admitted.scope,
        notification.id().to_owned(),
        key.clone(),
        notification.actions().clone(),
        Some(admitted.binding),
        Some(admitted.route),
    )?;
    let outcome = accept_portal_notification(
        generation,
        persistent,
        publication(key, trusted_label, &notification),
        upsert.revision,
        source,
        output,
        popup_suppressed,
    )?;
    if !outcome.retained {
        // Presentation declined the new revision. Keep its prior metadata and
        // reconcile any deactivation; never install the candidate's actions.
        super::portal_notifications::reconcile_archive(generation);
        return Ok(Delivery {
            #[cfg(test)]
            retained: None,
            retired: outcome.retired,
        });
    }
    generation.portal_notifications = retained;
    prune_notification_provenance(generation);
    super::portal_notifications::reconcile_archive(generation);
    Ok(Delivery {
        #[cfg(test)]
        retained: Some(upsert),
        retired: outcome.retired,
    })
}

/// The current authenticated application may withdraw its ID across launches.
/// An unknown or already withdrawn ID succeeds without a state change.
pub(super) fn remove(
    generation: &mut GenerationState,
    scope: &RetainedScope,
    id: &str,
) -> Result<()> {
    preference_source(scope)?;
    ensure!(
        id.len() <= crate::notification_portal::MAX_ID_BYTES && !id.contains('\0'),
        "invalid portal notification ID"
    );
    let previous = generation.portal_notifications.lookup_id(scope, id);
    if let Some((key, revision)) = previous.map(|entry| (entry.key().clone(), entry.revision())) {
        withdraw_portal_notification(generation, &key, revision);
        generation.portal_notifications.withdraw(scope, id);
    }
    Ok(())
}

#[cfg(test)]
#[path = "portal_notification_delivery_tests.rs"]
mod tests;
