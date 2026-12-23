//! The "Access to SeedDesk's files" page as a shared form: each kept Always
//! allow entry with its app name, place, read/write access and Forget.
//!
//! Each Forget button is bound to a monotonically increasing token for its
//! exact entry key, never its list position, so a list that changed while a
//! press was on its way never forgets another entry.

use std::collections::BTreeMap;

use seeddesk_control_ui::{Action, Model, Row, View};

use super::locale::text;
use super::model::{Controller, Problem};

const FORGET: &str = "forget:";

pub(crate) struct OwnFiles {
    controller: Controller,
    tokens: BTreeMap<String, u64>,
    next_token: u64,
}

impl OwnFiles {
    pub(crate) fn new() -> Self {
        Self::with_controller(Controller::new())
    }

    pub(super) fn with_controller(controller: Controller) -> Self {
        let mut model = Self {
            controller,
            tokens: BTreeMap::new(),
            next_token: 0,
        };
        model.synchronize_tokens();
        model
    }

    fn live(&self) -> bool {
        !self.controller.stale() && self.controller.entries().is_some()
    }

    /// Tokens are never reused during this page's lifetime, so a forgotten
    /// entry's control can never come to name another.
    fn synchronize_tokens(&mut self) {
        let Some(entries) = self.controller.entries() else {
            return;
        };
        self.tokens
            .retain(|key, _| entries.iter().any(|entry| entry.key == *key));
        for entry in entries {
            if !self.tokens.contains_key(&entry.key) {
                let Some(next) = self.next_token.checked_add(1) else {
                    continue;
                };
                self.next_token = next;
                self.tokens.insert(entry.key.clone(), next);
            }
        }
    }

    fn forget(&mut self, token_str: &str) {
        let key = self
            .tokens
            .iter()
            .find(|(_, token)| token.to_string() == token_str)
            .map(|(key, _)| key.clone());
        // An unknown token is refused by the controller without asking.
        self.controller.forget(key.as_deref().unwrap_or(""));
    }

    fn notice(&self) -> Option<String> {
        self.controller.problem().map(|problem| {
            text(match problem {
                Problem::Unavailable => "unavailable",
                Problem::Unconfirmed => "unconfirmed",
                Problem::InvalidReply => "invalid-reply",
                Problem::InvalidSelection => "invalid-selection",
                Problem::DesktopMismatch => "desktop-mismatch",
                Problem::DesktopInvalidEntry => "desktop-invalid-entry",
                Problem::DesktopRefused => "desktop-refused",
            })
            .to_owned()
        })
    }
}

impl Model for OwnFiles {
    fn view(&self) -> View {
        let live = self.live();
        let mut rows = vec![Row::text("explanation", text("explanation"))];
        match self.controller.entries() {
            None => rows.push(Row::text(
                "entries",
                text(if self.controller.problem().is_some() {
                    "unreadable"
                } else {
                    "loading"
                }),
            )),
            Some([]) => {
                rows.push(Row::text("entries", text("none")));
            }
            Some(entries) => {
                for entry in entries {
                    let Some(token) = self.tokens.get(&entry.key) else {
                        continue;
                    };
                    let id = format!("entry:{token}");
                    rows.push(Row::heading(&id, entry.app_label.clone()));
                    rows.push(Row::text(&format!("{id}:place"), entry.shown_place.clone()));
                    rows.push(Row::text(
                        &format!("{id}:access"),
                        text(if entry.write {
                            "access-write"
                        } else {
                            "access-read"
                        }),
                    ));
                    rows.push(
                        Row::button(format!("{id}:forget"), text("forget"), live)
                            .with_action(format!("{FORGET}{token}")),
                    );
                }
            }
        }
        rows.push(Row::button("refresh", text("refresh"), true));
        View {
            title: text("title").into(),
            rows,
            notice: self.notice(),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        match id.as_str() {
            "refresh" => self.controller.refresh(),
            other => {
                if let Some(token) = other.strip_prefix(FORGET) {
                    self.forget(token);
                }
            }
        }
        self.synchronize_tokens();
    }

    fn refresh(&mut self) {
        self.controller.refresh();
        self.synchronize_tokens();
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}
