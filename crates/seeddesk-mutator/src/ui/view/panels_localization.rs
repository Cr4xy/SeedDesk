//! Owned Mutator panel chrome backed by `seeddesk-mutator-locale`.
use seeddesk_locale::messages::OwnedMessage;

pub(crate) use seeddesk_mutator_locale::panels::{
    count, format, format_with_heading, is_notice_source, message, notice, notice_with_heading,
    plural, text, CATALOG,
};

pub(crate) fn account_rename_failure(
    panel: &crate::frontend::AccountsPanel,
) -> Option<crate::frontend::notice::Notice> {
    panel.renames.values().find_map(|rename| {
        let crate::frontend::AccountRenameState::Failed(reason) = &rename.state else {
            return None;
        };
        let label = panel
            .accounts
            .account(&rename.id)
            .map(|account| account.display_name())
            .unwrap_or(&rename.id);
        Some(notice_with_heading(
            "settings.error.rename",
            &[("label", label)],
            Some(reason.clone()),
            "settings.error.rename.overflow",
        ))
    })
}

pub(crate) fn template_catalog_notice(
    catalog: &crate::TemplateCatalog,
) -> Option<crate::frontend::notice::Notice> {
    (catalog.unreadable > 0).then(|| {
        let count = catalog.unreadable as u64;
        let source = OwnedMessage::new(
            &CATALOG,
            "dialog.unreadable_templates",
            &[("count", &count.to_string())],
            Some(count),
        );
        let result = match &catalog.first_reason {
            Some(detail) => {
                crate::frontend::notice::Notice::with_detail_block(source, detail.clone())
            }
            None => crate::frontend::notice::Notice::owned(source),
        };
        result.unwrap_or_else(crate::frontend::notice::Notice::raw)
    })
}
pub(crate) fn new_app_refusal_notice(
    reason: &str,
    location: &crate::NewAppLocation,
) -> crate::frontend::notice::Notice {
    let key = match (reason, location) {
        ("empty_title", crate::NewAppLocation::SeedDesk) => "dialog.error.app_title_seed",
        ("empty_title", _) => "dialog.error.app_title_repo",
        ("untranslatable_title", crate::NewAppLocation::SeedDesk) => {
            "dialog.error.app_directory_seed"
        }
        ("untranslatable_title", _) => "dialog.error.app_directory_repo",
        ("empty_description", _) => "dialog.error.app_description",
        _ => panic!("unknown NewAppRefusal discriminant {reason}"),
    };
    notice(key, &[], None)
}

/// Refresh the existing fields in place; drafts and request bodies are not
/// presentation messages and remain untouched.
pub(crate) fn refresh_retained_panels(window: &mut crate::frontend::Mutator) {
    if let Some(error) = &mut window.settings.error {
        if let Err(problem) = error.refresh() {
            let _ = crate::diagnostic_line(std::format!(
                "mutator_settings_error_locale_refresh_failed {problem}\n"
            ));
        }
    }
    let refresh = |error: &mut Option<crate::frontend::notice::Notice>| {
        if let Some(error) = error {
            if let Err(problem) = error.refresh() {
                let _ = crate::diagnostic_line(std::format!(
                    "mutator_panel_error_locale_refresh_failed {problem}\n"
                ));
            }
        }
    };
    refresh(&mut window.template_store_error);
    for pending in window.unsaved_template_messages.values_mut() {
        refresh(&mut pending.error);
    }
    if let Some(dialog) = &mut window.template_dialog {
        match dialog {
            crate::frontend::TemplateDialog::Choosing { error, .. }
            | crate::frontend::TemplateDialog::Naming { error, .. } => refresh(error),
        }
    }
    if let Some(form) = &mut window.new_app {
        refresh(&mut form.error);
    }
    for panel in &mut window.question_panels {
        panel.refresh_error();
    }
}

#[cfg(test)]
mod tests;
