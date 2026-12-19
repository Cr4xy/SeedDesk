use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

use super::{
    contributor_reference, Contributor, Entry, WishlistStore, MAX_DESCRIPTION_BYTES,
    MAX_REASON_BYTES, MAX_TITLE_BYTES,
};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List {
        #[serde(default)]
        offset: usize,
    },
    Read {
        id: String,
    },
    Add {
        title: String,
        problem: String,
        improvement: String,
        benefit: String,
    },
    Endorse {
        id: String,
        reason: String,
    },
    Object {
        id: String,
        reason: String,
    },
}

impl Request {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::List { offset } => ensure!(
                *offset <= u32::MAX as usize,
                "The wishlist offset is too large."
            ),
            Self::Read { id } => super::identity(id)?,
            Self::Add {
                title,
                problem,
                improvement,
                benefit,
            } => {
                super::text(title, MAX_TITLE_BYTES)?;
                ensure!(
                    !title.contains(['\n', '\t']),
                    "Use a single line for the title."
                );
                super::text(problem, MAX_DESCRIPTION_BYTES)?;
                super::text(improvement, MAX_DESCRIPTION_BYTES)?;
                super::text(benefit, MAX_REASON_BYTES)?;
            }
            Self::Endorse { id, reason } | Self::Object { id, reason } => {
                super::identity(id)?;
                super::text(reason, MAX_REASON_BYTES)?;
            }
        }
        Ok(())
    }
}

pub fn schema() -> Value {
    json!({
        "type": "object", "additionalProperties": false,
        "properties": {
            "action": {"type": "string", "enum": ["list", "read", "add", "endorse", "object"]},
            "offset": {"type": "integer", "minimum": 0, "maximum": u32::MAX, "description": "list page offset."},
            "id": {"type": "string", "pattern": "^[0-9a-f]{32}$", "description": "Entry id (read/endorse/object)."},
            "title": {"type": "string", "minLength": 1, "maxLength": MAX_TITLE_BYTES, "description": "Single-line title (add)."},
            "problem": {"type": "string", "minLength": 1, "maxLength": MAX_DESCRIPTION_BYTES, "description": "Harness obstacle met incidentally outside task scope (add)."},
            "improvement": {"type": "string", "minLength": 1, "maxLength": MAX_DESCRIPTION_BYTES, "description": "What to build and verify (add)."},
            "benefit": {"type": "string", "minLength": 1, "maxLength": MAX_REASON_BYTES, "description": "Concrete benefit to this task (add)."},
            "reason": {"type": "string", "minLength": 1, "maxLength": MAX_REASON_BYTES, "description": "Endorse: incidental obstacle + answer comments. Object: factual error or existing capability."}
        },
        "required": ["action"]
    })
}

/// Constructed by the trusted chat host, never from provider arguments.
#[derive(Debug)]
pub struct Gateway {
    pub shared_directory: PathBuf,
    pub chat: String,
}

impl Gateway {
    pub fn answer(&self, request: &Request) -> VmPortalReply {
        self.answer_for(request, super::Source::Chat)
    }

    pub fn answer_for(&self, request: &Request, source: super::Source) -> VmPortalReply {
        match self.execute(request, source) {
            Ok(data) => VmPortalReply::new(
                VmPortalOutcome::Ok,
                match request {
                    Request::List { .. } => "Read a page of harness wishlist entries.",
                    Request::Read { .. } => "Read the entry and its supporting experiences.",
                    Request::Add { .. } => "Saved the harness suggestion, reusing an existing entry if its title matched.",
                    Request::Endorse { .. } => "Recorded this chat's support. Each chat counts only once.",
                    Request::Object { .. } => "Recorded this chat's objection. Objections are counted apart from support and never cancel it.",
                },
                data,
            ),
            Err(error) => VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!("Could not complete the wishlist request: {error:#}"),
                json!({}),
            ),
        }
    }

    fn execute(&self, request: &Request, source: super::Source) -> Result<Value> {
        request.validate()?;
        super::identity(&self.chat)?;
        let store = WishlistStore::open(&self.shared_directory)?;
        let contributor = if source == super::Source::Chat {
            Contributor::chat(&self.chat)
        } else {
            Contributor {
                identity: &self.chat,
                source,
            }
        };
        match request {
            Request::List { offset } => {
                let entries = store.entries()?;
                let page = entries
                    .iter()
                    .skip(*offset)
                    .take(20)
                    .map(|entry| {
                        json!({
                            "id": entry.id, "title": entry.title,
                            "problem_summary": entry.problem.chars().take(240).collect::<String>(),
                            "created_at": crate::manager_event_timestamp(entry.created_unix_ms),
                            "created_unix_ms": entry.created_unix_ms,
                            "additional_chats": entry.endorsements.len(),
                            "objecting_chats": entry.objections.len(),
                            "comments_from_the_person": entry.comments.len(),
                            "already_contributed": contributed(entry, &self.chat),
                            "chat_underway": entry.chat_is_underway(),
                            "creation_pending": entry.preparation.is_some(),
                        })
                    })
                    .collect::<Vec<_>>();
                let next = offset.saturating_add(page.len());
                Ok(
                    json!({"entries": page, "total": entries.len(), "next_offset": (next < entries.len()).then_some(next)}),
                )
            }
            Request::Read { id } => {
                let entries = store.entries()?;
                let entry = entries
                    .iter()
                    .find(|entry| entry.id == *id)
                    .context("That entry was removed. Read the current list.")?;
                Ok(detail(entry, &self.chat))
            }
            Request::Add {
                title,
                problem,
                improvement,
                benefit,
            } => {
                let entry = store.add(contributor, title, problem, improvement, benefit)?;
                Ok(detail(&entry, &self.chat))
            }
            Request::Endorse { id, reason } => {
                let entry = store.endorse(id, contributor, reason)?;
                Ok(detail(&entry, &self.chat))
            }
            Request::Object { id, reason } => {
                let entry = store.object(id, contributor, reason)?;
                Ok(detail(&entry, &self.chat))
            }
        }
    }
}

pub(super) fn contributed(entry: &Entry, contributor: &str) -> bool {
    entry.judged_by(contributor)
}

/// One whole entry as an agent reads it, for the contributor that is reading.
/// A chat is named by the link that opens it and a Merge Manager repair by its
/// operation, since a repair cannot be opened.
pub(super) fn detail(entry: &Entry, contributor: &str) -> Value {
    json!({
        "id": entry.id, "title": entry.title, "problem": entry.problem,
        "improvement": entry.improvement, "benefit": entry.benefit,
        "creator_chat": contributor_reference(entry.creator_source, &entry.creator, "Original supporting", None),
        "created_at": crate::manager_event_timestamp(entry.created_unix_ms),
        "created_unix_ms": entry.created_unix_ms,
        "additional_chats": entry.endorsements.len(),
        "objecting_chats": entry.objections.len(),
        "already_contributed": contributed(entry, contributor),
        "chat_underway": entry.chat_is_underway(),
        "creation_pending": entry.preparation.is_some(),
        "endorsements": entry.endorsements.iter().map(|endorsement| json!({
            "chat": contributor_reference(endorsement.source, &endorsement.chat, "Supporting", None),
            "reason": endorsement.reason,
            "created_at": crate::manager_event_timestamp(endorsement.created_unix_ms),
        })).collect::<Vec<_>>(),
        "objections": entry.objections.iter().map(|objection| json!({
            "chat": contributor_reference(objection.source, &objection.chat, "Objecting", None),
            "reason": objection.reason,
            "created_at": crate::manager_event_timestamp(objection.created_unix_ms),
        })).collect::<Vec<_>>(),
        "comments_from_the_person": entry.comments.iter().map(|comment| json!({
            "text": comment.text,
            "written_at": crate::manager_event_timestamp(comment.created_unix_ms),
        })).collect::<Vec<_>>(),
    })
}
