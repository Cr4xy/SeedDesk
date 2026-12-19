//! Presentation of generation-declared desktop actions and launcher targets.
//! The desktop supplies the action list, defaults and conflict explanations.
use super::shortcuts::Row;
use crate::localization::{message_with_detail, text as t};

pub const CATEGORY: &str = "@desktop";

pub fn operations(row: &Row) -> Vec<&'static str> {
    match row.kind.as_str() {
        "desktop" => vec!["Change…", "Enable", "Disable", "Restore default"],
        "launch" => vec!["Change…", "Enable", "Disable", "Remove binding"],
        "command" => vec!["Change…", "Edit…", "Enable", "Disable", "Remove"],
        _ => vec!["Change…", "Enable", "Disable", "Forget permission"],
    }
    .into_iter()
    .map(t)
    .collect()
}

/// What pressing the button at `operation` asks for. `edit` is this window's
/// own question; every other answer is the desktop's operation name.
pub fn operation_name(row: &Row, operation: usize) -> Option<&'static str> {
    let names: &[&'static str] = if row.kind == "command" {
        &["change", "edit", "enable", "disable", "remove-command"]
    } else {
        &["change", "enable", "disable", "forget"]
    };
    names.get(operation).copied()
}

pub fn operation_description(row: &Row, operation: usize) -> String {
    let generic = matches!(row.kind.as_str(), "desktop" | "launch" | "command");
    let (key, heading) = match operation_name(row, operation) {
        Some("change") if generic => ("shortcut-change", "shortcut-change-generic-heading"),
        Some("change") => ("shortcut-change", "shortcut-change-heading"),
        Some("enable") if generic => ("shortcut-enable", "shortcut-enable-generic-heading"),
        Some("enable") => ("shortcut-enable", "shortcut-enable-heading"),
        Some("disable") if generic => ("shortcut-disable", "shortcut-disable-generic-heading"),
        Some("disable") => ("shortcut-disable", "shortcut-disable-heading"),
        Some("edit") => ("shortcut-edit-command", "shortcut-edit-command-heading"),
        Some("remove-command") => ("shortcut-remove-command", "shortcut-remove-command-heading"),
        _ => match row.kind.as_str() {
            "desktop" => ("shortcut-restore", "shortcut-restore-heading"),
            "launch" => ("shortcut-remove", "shortcut-remove-heading"),
            _ => ("shortcut-forget", "shortcut-forget-heading"),
        },
    };
    message_with_detail(
        key,
        &[("action", &row.description)],
        heading,
        &row.description,
    )
}
pub fn status(row: &Row) -> &'static str {
    t(match row.kind.as_str() {
        "fixed" => "Fixed gesture",
        "desktop" | "launch" | "command" if row.live => "Available",
        "desktop" | "launch" | "command" => "Unavailable",
        _ if row.live => "Application registered",
        _ => "Application closed or not registered",
    })
}
pub fn detail(row: &Row) -> String {
    if let Some(error) = &row.save_error {
        return error.clone();
    }
    if let Some(problem) = &row.problem {
        return problem.clone();
    }
    match row.save_status.as_deref() {
        Some("saving") => t("Applied; saving bindings…").into(),
        Some("saved") => t("Bindings saved").into(),
        Some("failed" | "unconfirmed") => {
            t("The live bindings are not confirmed saved. Change the binding again to retry.")
                .into()
        }
        _ if row.kind == "command" && !row.command.is_empty() => message_with_detail(
            if row.terminal {
                "command-runs-in-terminal"
            } else {
                "command-runs"
            },
            &[("command", &row.command)],
            "command-runs-heading",
            &row.command,
        ),
        _ => String::new(),
    }
}
