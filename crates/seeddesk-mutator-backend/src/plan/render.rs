//! A plan as the text an agent reads back: compact lines with the names it
//! uses in its next call, and the same view as structured tool content.

use std::fmt::Write as _;

use anyhow::{Context as _, Result};
use serde_json::{json, Value};

use super::tools::PlanView;
use super::{
    effective_status, normalize_name, ChildStanding, ChildView, Item, Plan, PlanChanges, Section,
    SectionKind, Status,
};

pub struct Context<'a> {
    pub child: &'a dyn Fn(&str) -> Option<ChildView>,
    pub clock: &'a dyn Fn(u64) -> String,
}

pub const fn glyph(status: Status) -> &'static str {
    match status {
        Status::Todo => "[ ]",
        Status::Doing => "[>]",
        Status::Done => "[x]",
        Status::Blocked => "[!]",
        Status::Dropped => "[-]",
    }
}

pub fn child_words(view: &ChildView) -> String {
    let mut words = match view.standing {
        ChildStanding::Working => "working".to_owned(),
        ChildStanding::Reported => "reported, waiting to be merged".to_owned(),
        ChildStanding::Reviewed => "review completed, nothing to merge".to_owned(),
        ChildStanding::Merged => "merged".to_owned(),
        ChildStanding::Landed => "landed on canonical".to_owned(),
        ChildStanding::ArchivedUnmerged => "archived before its work was merged".to_owned(),
        ChildStanding::Unknown => "its record cannot be read".to_owned(),
    };
    if view.taken_over {
        words.push_str(", taken over by the person");
    }
    if let Some(plan) = &view.plan {
        words.push_str("; its plan ");
        words.push_str(&plan.line());
    }
    words
}

fn section_counts(section: &Section, context: &Context<'_>) -> (usize, usize) {
    let mut done = 0;
    let mut total = 0;
    for item in &section.items {
        match status_of(item, context) {
            Status::Dropped => continue,
            Status::Done => done += 1,
            _ => {}
        }
        total += 1;
    }
    (done, total)
}

fn status_of(item: &Item, context: &Context<'_>) -> Status {
    let view = item.child.as_deref().and_then(context.child);
    effective_status(item, view.as_ref())
}

fn heading(plan: &Plan, context: &Context<'_>) -> String {
    let summary = plan.summary(context.child);
    let title = if plan.title.is_empty() {
        "this chat's plan"
    } else {
        &plan.title
    };
    format!("Plan: {title} — {}", summary.line())
}

fn section_line(section: &Section, context: &Context<'_>) -> String {
    let (done, total) = section_counts(section, context);
    let mut line = format!("{} {}", section.id, section.title);
    let mut traits = Vec::new();
    if section.kind == SectionKind::Wave {
        traits.push("wave".to_owned());
    }
    if let Some(after) = &section.after {
        traits.push(format!("after {after}"));
    }
    if !traits.is_empty() {
        let _ = write!(line, " ({})", traits.join(", "));
    }
    let _ = write!(line, " — {done}/{total} done");
    line
}

fn item_line(item: &Item, context: &Context<'_>) -> String {
    let status = status_of(item, context);
    let mut line = format!("{} {} {}", glyph(status), item.id, item.title);
    if let Some(commit) = &item.commit {
        let _ = write!(line, " ✓ {}", short(commit));
    }
    match status {
        Status::Doing if item.child.is_none() => {
            let _ = write!(line, "  (since {})", (context.clock)(item.changed_unix_ms));
        }
        Status::Blocked | Status::Dropped if !item.note.is_empty() => {
            let _ = write!(line, " — {}: {}", status.key(), first_line(&item.note));
        }
        _ => {}
    }
    // Dependencies are listed as named, finished or not: their own lines say
    // where each stands.
    if status.is_open() && !item.depends_on.is_empty() {
        let _ = write!(line, "  (needs {})", item.depends_on.join(", "));
    }
    if let Some(child) = &item.child {
        let words = (context.child)(child).map_or_else(
            || "its record cannot be read".to_owned(),
            |view| child_words(&view),
        );
        let _ = write!(line, " → chat {child} ({words})");
    }
    line
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

pub fn full(plan: &Plan, context: &Context<'_>) -> String {
    if plan.sections.is_empty() {
        return "This chat has no plan yet. Write one with plan_update: sections, each with its items."
            .to_owned();
    }
    let mut text = heading(plan, context);
    for section in &plan.sections {
        text.push('\n');
        text.push_str(&section_line(section, context));
        for item in &section.items {
            text.push_str("\n  ");
            text.push_str(&item_line(item, context));
            for line in item.detail.lines() {
                let _ = write!(text, "\n    {line}");
            }
            if !item.note.is_empty() {
                let label = if item.status == Status::Done {
                    "Evidence"
                } else {
                    "Reason"
                };
                let _ = write!(text, "\n    {label}: {}", item.note);
            }
            if let Some(commit) = &item.commit {
                let _ = write!(text, "\n    Commit: {commit}");
            }
        }
    }
    text
}

pub fn remaining(plan: &Plan, context: &Context<'_>) -> String {
    let mut text = String::new();
    let title = if plan.title.is_empty() {
        String::new()
    } else {
        format!(": {}", plan.title)
    };
    let _ = write!(text, "What is left of the plan{title}");
    let mut any = false;
    for section in &plan.sections {
        let open = section
            .items
            .iter()
            .filter(|item| status_of(item, context).is_open())
            .collect::<Vec<_>>();
        if open.is_empty() {
            continue;
        }
        any = true;
        let _ = write!(text, "\n\n{} {}", section.id, section.title);
        if let Some(after) = &section.after {
            let _ = write!(text, " (after {after})");
        }
        for item in open {
            let status = status_of(item, context);
            let _ = write!(text, "\n- {} {}", item.id, item.title);
            match status {
                Status::Doing => text.push_str(" [in progress]"),
                Status::Blocked => {
                    let _ = write!(text, " [blocked: {}]", first_line(&item.note));
                }
                _ => {}
            }
            if !item.depends_on.is_empty() {
                let _ = write!(text, " (needs {})", item.depends_on.join(", "));
            }
            if let Some(child) = &item.child {
                let _ = write!(text, " (chat {child})");
            }
            for line in item.detail.lines() {
                let _ = write!(text, "\n  {line}");
            }
        }
    }
    if !any {
        text.push_str("\n\nNothing is left: every item is done or dropped.");
    }
    text
}

pub fn item(plan: &Plan, name: &str, context: &Context<'_>) -> Result<String> {
    let name = normalize_name(name);
    let (section, item) = plan
        .items()
        .find(|(_, item)| item.id == name)
        .with_context(|| format!("there is no item {name}"))?;
    let status = status_of(item, context);
    let mut text = format!(
        "{} {} — {} since {}\nSection {} {}",
        item.id,
        item.title,
        status.key(),
        (context.clock)(item.changed_unix_ms),
        section.id,
        section.title
    );
    if !item.detail.is_empty() {
        text.push_str("\nDetail:");
        for line in item.detail.lines() {
            let _ = write!(text, "\n  {line}");
        }
    }
    if !item.depends_on.is_empty() {
        let _ = write!(text, "\nNeeds: {}", item.depends_on.join(", "));
    }
    if let Some(child) = &item.child {
        let words = (context.child)(child).map_or_else(
            || "its record cannot be read".to_owned(),
            |view| child_words(&view),
        );
        let _ = write!(text, "\nDone by chat {child}: {words}");
    }
    if !item.note.is_empty() {
        let label = match item.status {
            Status::Done => "Evidence",
            _ => "Reason",
        };
        let _ = write!(text, "\n{label}: {}", item.note);
    }
    if let Some(commit) = &item.commit {
        let _ = write!(
            text,
            "\nCommit: {commit}, on this chat's branch when the item was ticked"
        );
    }
    if !item.history.is_empty() {
        text.push_str("\nHistory:");
        for change in &item.history {
            let _ = write!(
                text,
                "\n  {} {}",
                (context.clock)(change.at_unix_ms),
                change.status.key()
            );
            if !change.note.is_empty() {
                let _ = write!(text, ": {}", change.note);
            }
        }
    }
    Ok(text)
}

pub fn summary(plan: &Plan, context: &Context<'_>) -> String {
    if plan.sections.is_empty() {
        return "This chat has no plan yet.".to_owned();
    }
    let mut text = heading(plan, context);
    let sections = plan
        .sections
        .iter()
        .map(|section| {
            let (done, total) = section_counts(section, context);
            format!("{} {} {done}/{total}", section.id, section.title)
        })
        .collect::<Vec<_>>();
    let _ = write!(text, "\n{}", sections.join(" · "));
    let blocked = plan
        .items()
        .filter(|(_, item)| status_of(item, context) == Status::Blocked)
        .map(|(_, item)| {
            if item.note.is_empty() {
                item.id.clone()
            } else {
                format!("{} ({})", item.id, first_line(&item.note))
            }
        })
        .collect::<Vec<_>>();
    if !blocked.is_empty() {
        let _ = write!(text, "\nBlocked: {}", blocked.join(", "));
    }
    let updated = (context.clock)(plan.updated_unix_ms);
    let _ = write!(text, "\nLast changed {updated}.");
    text
}

/// The requested view for providers that consume `structuredContent` instead
/// of MCP text blocks. Keep the content here, alongside the text renderer:
/// a counts-only envelope cannot let an agent read back its plan.
pub fn content(
    plan: &Plan,
    view: PlanView,
    name: Option<&str>,
    context: &Context<'_>,
) -> Result<Value> {
    let summary = plan.summary(context.child);
    let mut content = json!({
        "view": view.key(), "title": plan.title, "revision": plan.revision,
        "done": summary.done, "total": summary.total,
        "blocked": summary.blocked, "current": summary.current,
        "updated_unix_ms": summary.updated_unix_ms,
    });
    let section_content = |section: &Section| {
        json!({"id": section.id, "title": section.title,
            "kind": section.kind, "after": section.after})
    };
    let item_content = |item: &Item| {
        json!({
            "id": item.id, "title": item.title, "detail": item.detail,
            "status": status_of(item, context), "child": item.child,
            "depends_on": item.depends_on,
            "evidence": if item.status == Status::Done { &item.note } else { "" },
            "reason": if item.status == Status::Done { "" } else { &item.note },
            "commit": item.commit, "history": item.history,
            "added_unix_ms": item.added_unix_ms, "changed_unix_ms": item.changed_unix_ms,
        })
    };
    match view {
        PlanView::Full | PlanView::Remaining => {
            content["sections"] = plan
                .sections
                .iter()
                .filter_map(|section| {
                    let items = section
                        .items
                        .iter()
                        .filter(|item| view == PlanView::Full || status_of(item, context).is_open())
                        .map(item_content)
                        .collect::<Vec<_>>();
                    if view == PlanView::Remaining && items.is_empty() {
                        return None;
                    }
                    let mut content = section_content(section);
                    content["items"] = json!(items);
                    Some(content)
                })
                .collect();
        }
        PlanView::Item => {
            let name = normalize_name(name.context("view item needs the item's name")?);
            let (section, item) = plan
                .items()
                .find(|(_, item)| item.id == name)
                .with_context(|| format!("there is no item {name}"))?;
            content["section"] = section_content(section);
            content["item"] = item_content(item);
        }
        PlanView::Summary => {
            content["sections"] = plan
                .sections
                .iter()
                .map(|section| {
                    let (done, total) = section_counts(section, context);
                    let mut content = section_content(section);
                    content["done"] = json!(done);
                    content["total"] = json!(total);
                    content
                })
                .collect();
        }
    }
    Ok(content)
}

/// Default reply stays bounded to this call's changes; explicit views return structured fields only
/// (portal emits JSON text for text-only clients).
pub fn mutation(
    plan: Option<&Plan>,
    result: Result<&PlanChanges, &str>,
    view: Option<PlanView>,
    context: &Context<'_>,
) -> Result<(String, Value)> {
    let mut content = match (plan, view) {
        (Some(plan), Some(view)) => self::content(plan, view, None, context)?,
        _ => json!({"view": view.map_or("receipt", PlanView::key)}),
    };
    let summary = plan.map(|plan| plan.summary(context.child));
    content["plan"] = json!(plan.is_some());
    content["revision"] = json!(plan.map(|plan| plan.revision));
    content["done"] = json!(summary.as_ref().map_or(0, |s| s.done));
    content["total"] = json!(summary.as_ref().map_or(0, |s| s.total));
    content["blocked"] = json!(summary.as_ref().map_or(0, |s| s.blocked));
    content["current"] = json!(summary.as_ref().and_then(|s| s.current.as_ref()));
    content["item_count"] = json!(plan.map_or(0, Plan::item_count));
    content["section_count"] = json!(plan.map_or(0, |p| p.sections.len()));
    let empty = PlanChanges::default();
    let changes = result.as_ref().copied().unwrap_or(&empty);
    content["applied"] = json!(result.is_ok());
    content["changed"] = json!(changes.messages);
    content["changed_ids"] = json!({"sections": changes.sections, "items": changes.items,
        "title": changes.title});
    content["change_count"] = json!(changes.count);

    let mut text = match result {
        Ok(_) => changes.messages.join(" "),
        Err(reason) => {
            // Parser/validation errors can quote caller-supplied names. Keep
            // even a malformed call bounded, at a UTF-8 boundary.
            const MAX_REFUSAL_BYTES: usize = 1024;
            let mut end = reason.len().min(MAX_REFUSAL_BYTES);
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            let truncated = end < reason.len();
            let reason = &reason[..end];
            content["refusal"] = json!({"reason": reason, "truncated": truncated});
            format!(
                "Nothing was changed: {reason}{}",
                if truncated { "…" } else { "" }
            )
        }
    };
    if result.is_ok() {
        content["refusal"] = Value::Null;
    }
    if let (Some(plan), Some(summary)) = (plan, summary) {
        let _ = write!(text, "\nRevision {} · {}", plan.revision, summary.line());
    } else {
        text.push_str("\nThis chat has no plan yet.");
    }
    text.push_str("\nUse plan_read for details and history.");
    content["text"] = json!(text);
    Ok((text, content))
}
