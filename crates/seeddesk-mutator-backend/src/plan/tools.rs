//! Schemas and parsers for `plan_update` and `plan_read`; both route through
//! `coordinator_tools.rs`, which re-checks chat roles on every call and is the plan's sole writer.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    Edit, Mark, Move, NewItem, NewSection, Place, PlanUpdate, SectionKind, Status,
    MAX_DEPENDENCIES, MAX_DETAIL_BYTES, MAX_NOTE_BYTES, MAX_TITLE_BYTES,
};

pub const PLAN_UPDATE_TOOL: &str = "plan_update";
pub const PLAN_READ_TOOL: &str = "plan_read";
/// The tools a coordinator and every chat a coordinator started are shown.
pub const PLAN_TOOL_NAMES: [&str; 2] = [PLAN_UPDATE_TOOL, PLAN_READ_TOOL];

pub const PLAN_UPDATE_DESCRIPTION: &str = "Atomically update this chat's live Mutator plan (sections/add/edit/move/start/done/evidence/block/drop/reopen; optional response_view).";

pub const PLAN_READ_DESCRIPTION: &str =
    "Read this chat's (or chat's) plan: view full, remaining, item, or summary.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanView {
    #[default]
    Full,
    Remaining,
    Item,
    Summary,
}

impl PlanView {
    pub const ALL: [Self; 4] = [Self::Full, Self::Remaining, Self::Item, Self::Summary];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Remaining => "remaining",
            Self::Item => "item",
            Self::Summary => "summary",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.key() == key)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRead {
    #[serde(default)]
    pub view: PlanView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
}

impl PlanRead {
    pub fn validate(&self) -> Result<()> {
        match (self.view, &self.item) {
            (PlanView::Item, None) => bail!("view item needs the item's name in item"),
            (PlanView::Item, Some(_)) | (_, None) => {}
            (_, Some(_)) => bail!("item is read with view item"),
        }
        if let Some(chat) = &self.chat {
            anyhow::ensure!(
                crate::is_chat_identity(chat),
                "chat must be the exact 32-character identity of a chat"
            );
        }
        Ok(())
    }
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a serde_json::Map<String, Value>> {
    value
        .as_object()
        .with_context(|| format!("{what} must be an object"))
}

fn only_keys(value: &Value, what: &str, allowed: &[&str]) -> Result<()> {
    if let Some(unknown) = object(value, what)?
        .keys()
        .find(|key| !allowed.contains(&key.as_str()))
    {
        bail!("{what} takes only {}, not {unknown}", allowed.join(", "));
    }
    Ok(())
}

fn text(value: &Value, key: &str, what: &str) -> Result<Option<String>> {
    match value.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => bail!("{key} of {what} must be text"),
    }
}

fn required_text(value: &Value, key: &str, what: &str) -> Result<String> {
    text(value, key, what)?.with_context(|| format!("{what} needs {key}"))
}

fn list<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    match value.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => bail!("{key} must be a list"),
    }
}

fn names(value: &Value, key: &str) -> Result<Vec<String>> {
    list(value, key)?
        .iter()
        .map(|name| {
            name.as_str()
                .map(str::to_owned)
                .with_context(|| format!("every entry of {key} must be a name such as B2"))
        })
        .collect()
}

fn status(value: &Value, what: &str) -> Result<Status> {
    match text(value, "status", what)?.as_deref() {
        None | Some("todo") => Ok(Status::Todo),
        Some("doing") => Ok(Status::Doing),
        Some("done") => Ok(Status::Done),
        Some(other) => bail!("status of {what} is todo, doing or done, not {other}"),
    }
}

fn place(value: &Value, what: &str) -> Result<Place> {
    match (text(value, "after", what)?, text(value, "before", what)?) {
        (Some(_), Some(_)) => bail!("{what} takes after or before, not both"),
        (Some(after), None) => Ok(Place::After(after)),
        (None, Some(before)) => Ok(Place::Before(before)),
        (None, None) => Ok(Place::End),
    }
}

fn kind(value: &Value, what: &str) -> Result<Option<SectionKind>> {
    text(value, "kind", what)?
        .map(|kind| {
            SectionKind::from_key(&kind)
                .with_context(|| format!("kind of {what} is phase or wave, not {kind}"))
        })
        .transpose()
}

fn new_item(value: &Value, in_section: bool) -> Result<NewItem> {
    let what = if in_section {
        "an item of a new section"
    } else {
        "an entry of add"
    };
    let mut allowed = vec!["title", "detail", "status", "depends_on", "child"];
    if !in_section {
        allowed.extend(["section", "after", "before"]);
    }
    only_keys(value, what, &allowed)?;
    Ok(NewItem {
        section: if in_section {
            String::new()
        } else {
            required_text(value, "section", what)?
        },
        title: required_text(value, "title", what)?,
        detail: text(value, "detail", what)?.unwrap_or_default(),
        status: status(value, what)?,
        place: if in_section {
            Place::End
        } else {
            place(value, what)?
        },
        depends_on: names(value, "depends_on")?,
        child: text(value, "child", what)?,
    })
}

/// Validate before mutating so an invalid response_view cannot mask a committed write.
pub fn parse_response_view(arguments: &Value) -> Result<Option<PlanView>> {
    match text(arguments, "response_view", PLAN_UPDATE_TOOL)?.as_deref() {
        None | Some("receipt") => Ok(None),
        Some("remaining") => Ok(Some(PlanView::Remaining)),
        Some("summary") => Ok(Some(PlanView::Summary)),
        Some("full") => Ok(Some(PlanView::Full)),
        Some(other) => bail!("response_view is receipt, remaining, summary or full, not {other}"),
    }
}

pub fn parse_update(arguments: &Value) -> Result<PlanUpdate> {
    only_keys(
        arguments,
        PLAN_UPDATE_TOOL,
        &[
            "title",
            "sections",
            "add",
            "edit",
            "move",
            "reopen",
            "start",
            "block",
            "drop",
            "done",
            "evidence",
            "response_view",
        ],
    )?;
    parse_response_view(arguments)?;
    let mut update = PlanUpdate {
        title: text(arguments, "title", PLAN_UPDATE_TOOL)?,
        ..PlanUpdate::default()
    };
    for section in list(arguments, "sections")? {
        let what = "an entry of sections";
        only_keys(section, what, &["title", "kind", "after", "items"])?;
        update.sections.push(NewSection {
            title: required_text(section, "title", what)?,
            kind: kind(section, what)?.unwrap_or_default(),
            after: text(section, "after", what)?,
            items: list(section, "items")?
                .iter()
                .map(|item| new_item(item, true))
                .collect::<Result<_>>()?,
        });
    }
    update.add = list(arguments, "add")?
        .iter()
        .map(|item| new_item(item, false))
        .collect::<Result<_>>()?;
    for edit in list(arguments, "edit")? {
        let what = "an entry of edit";
        only_keys(
            edit,
            what,
            &[
                "id",
                "title",
                "detail",
                "depends_on",
                "child",
                "kind",
                "after",
            ],
        )?;
        update.edit.push(Edit {
            id: required_text(edit, "id", what)?,
            title: text(edit, "title", what)?,
            detail: text(edit, "detail", what)?,
            depends_on: edit
                .get("depends_on")
                .map(|_| names(edit, "depends_on"))
                .transpose()?,
            // An empty name takes the binding or the predecessor away.
            child: text(edit, "child", what)?
                .map(|child| Some(child).filter(|child| !child.trim().is_empty())),
            kind: kind(edit, what)?,
            after: text(edit, "after", what)?
                .map(|after| Some(after).filter(|after| !after.trim().is_empty())),
        });
    }
    for movement in list(arguments, "move")? {
        let what = "an entry of move";
        only_keys(movement, what, &["id", "section", "after", "before"])?;
        update.moves.push(Move {
            id: required_text(movement, "id", what)?,
            section: text(movement, "section", what)?,
            place: place(movement, what)?,
        });
    }
    let plain = |key: &str| -> Result<Vec<Mark>> {
        Ok(names(arguments, key)?
            .into_iter()
            .map(|id| Mark {
                id,
                ..Mark::default()
            })
            .collect())
    };
    let reasoned = |key: &str| -> Result<Vec<Mark>> {
        list(arguments, key)?
            .iter()
            .map(|mark| {
                let what = format!("an entry of {key}");
                only_keys(mark, &what, &["id", "reason"])?;
                Ok(Mark {
                    id: required_text(mark, "id", &what)?,
                    note: required_text(mark, "reason", &what)?,
                    commit: None,
                })
            })
            .collect()
    };
    update.reopen = plain("reopen")?;
    update.start = plain("start")?;
    update.block = reasoned("block")?;
    update.drop = reasoned("drop")?;
    update.done = plain("done")?;
    for mark in list(arguments, "evidence")? {
        let what = "an entry of evidence";
        only_keys(mark, what, &["id", "evidence", "commit"])?;
        let evidence = Mark {
            id: required_text(mark, "id", what)?,
            note: text(mark, "evidence", what)?.unwrap_or_default(),
            commit: text(mark, "commit", what)?,
        };
        // An item named in done and in evidence is one tick with its
        // evidence, never two.
        let id = super::normalize_name(&evidence.id);
        update
            .done
            .retain(|done| super::normalize_name(&done.id) != id);
        update.done.push(evidence);
    }
    Ok(update)
}

pub fn parse_read(arguments: &Value) -> Result<PlanRead> {
    only_keys(arguments, PLAN_READ_TOOL, &["view", "item", "chat"])?;
    let read = PlanRead {
        view: match text(arguments, "view", PLAN_READ_TOOL)? {
            None => PlanView::Full,
            Some(view) => PlanView::from_key(&view)
                .with_context(|| format!("view is full, remaining, item or summary, not {view}"))?,
        },
        item: text(arguments, "item", PLAN_READ_TOOL)?,
        chat: text(arguments, "chat", PLAN_READ_TOOL)?.map(|chat| chat.trim().to_owned()),
    };
    read.validate()?;
    Ok(read)
}

fn title_schema() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": MAX_TITLE_BYTES})
}

fn name_list() -> Value {
    json!({"type": "array", "items": {"type": "string"}})
}

fn item_properties(in_section: bool) -> Value {
    let mut properties = json!({
        "title": title_schema(),
        "detail": {"type": "string", "maxLength": MAX_DETAIL_BYTES},
        "status": {"type": "string", "enum": ["todo", "doing", "done"]},
        "depends_on": {"type": "array", "maxItems": MAX_DEPENDENCIES, "items": {"type": "string"}},
        "child": {"type": "string", "pattern": "^[0-9a-f]{32}$"}
    });
    if !in_section {
        properties["section"] = json!({"type": "string"});
        properties["after"] = json!({"type": "string"});
        properties["before"] = json!({"type": "string"});
    }
    properties
}

pub fn update_schema() -> Value {
    let reasoned = || {
        json!({"type": "array", "items": {
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "reason": {"type": "string", "minLength": 1, "maxLength": MAX_NOTE_BYTES}
            },
            "required": ["id", "reason"],
            "additionalProperties": false
        }})
    };
    json!({
        "type": "object",
        "properties": {
            "response_view": {"type": "string", "enum": ["receipt", "remaining", "summary", "full"],
                "default": "receipt"},
            "title": title_schema(),
            "sections": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "title": title_schema(),
                    "kind": {"type": "string", "enum": ["phase", "wave"]},
                    "after": {"type": "string"},
                    "items": {"type": "array", "items": {
                        "type": "object", "properties": item_properties(true),
                        "required": ["title"], "additionalProperties": false
                    }}
                },
                "required": ["title"],
                "additionalProperties": false
            }},
            "add": {"type": "array", "items": {
                "type": "object", "properties": item_properties(false),
                "required": ["section", "title"], "additionalProperties": false
            }},
            "edit": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "title": title_schema(),
                    "detail": {"type": "string", "maxLength": MAX_DETAIL_BYTES},
                    "depends_on": {"type": "array", "maxItems": MAX_DEPENDENCIES, "items": {"type": "string"}},
                    "child": {"type": "string"},
                    "kind": {"type": "string", "enum": ["phase", "wave"]},
                    "after": {"type": "string"}
                },
                "required": ["id"],
                "additionalProperties": false
            }},
            "move": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "section": {"type": "string"},
                    "after": {"type": "string"},
                    "before": {"type": "string"}
                },
                "required": ["id"],
                "additionalProperties": false
            }},
            "reopen": name_list(),
            "start": name_list(),
            "block": reasoned(),
            "drop": reasoned(),
            "done": name_list(),
            "evidence": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "evidence": {"type": "string", "maxLength": MAX_NOTE_BYTES},
                    "commit": {"type": "string", "pattern": "^[0-9a-f]{40}$"}
                },
                "required": ["id"],
                "additionalProperties": false
            }}
        },
        "additionalProperties": false
    })
}

pub fn read_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "view": {"type": "string", "enum": PlanView::ALL.map(PlanView::key)},
            "item": {"type": "string"},
            "chat": {"type": "string", "pattern": "^[0-9a-f]{32}$"}
        },
        "additionalProperties": false
    })
}
