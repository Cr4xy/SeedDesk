//! The form actor owns ScreenSharing, so all Controller desktop calls run on that actor.
//! Forget binds a token per exact program rather than list index so concurrent list updates never
//! forget the wrong entry.

use std::collections::BTreeMap;

use seeddesk_control_ui::{Action, Model, Row, View};

use super::locale::{format, text};
use super::model::{Controller, Problem};

const REMEMBER_ON: &str = "remember-on";
const REMEMBER_OFF: &str = "remember-off";
const REMEMBER_OFF_CONFIRMED: &str = "remember-off:confirm";
const REMEMBER_KEPT: &str = "remember-off:keep";
const FORGET: &str = "forget:";

pub(in crate::pages) struct ScreenSharing {
    controller: Controller,
    tokens: BTreeMap<String, u64>,
    next_token: u64,
    /// Turning remembering off was pressed while programs are remembered, all of which that
    /// forgets, and waits for its second press.
    confirming: bool,
}

impl ScreenSharing {
    pub(in crate::pages) fn new() -> Self {
        Self::with_controller(Controller::new())
    }

    pub(super) fn with_controller(controller: Controller) -> Self {
        let mut model = Self {
            controller,
            tokens: BTreeMap::new(),
            next_token: 0,
            confirming: false,
        };
        model.synchronize_tokens();
        model
    }

    fn live(&self) -> bool {
        !self.controller.stale() && self.controller.snapshot().is_some()
    }

    /// Whether turning remembering off now would forget anything.
    fn would_forget(&self) -> bool {
        self.live()
            && self
                .controller
                .snapshot()
                .is_some_and(|snapshot| snapshot.remember && !snapshot.programs.is_empty())
    }

    /// Tokens are never reused during this page's lifetime, so a forgotten
    /// program's control can never come to name another.
    fn synchronize_tokens(&mut self) {
        let Some(snapshot) = self.controller.snapshot() else {
            return;
        };
        self.tokens
            .retain(|program, _| snapshot.programs.iter().any(|row| row.program == *program));
        for row in &snapshot.programs {
            if !self.tokens.contains_key(&row.program) {
                let Some(next) = self.next_token.checked_add(1) else {
                    continue;
                };
                self.next_token = next;
                self.tokens.insert(row.program.clone(), next);
            }
        }
    }

    fn forget(&mut self, key: &str) {
        let program = self
            .tokens
            .iter()
            .find(|(_, token)| token.to_string() == key)
            .map(|(program, _)| program.clone());
        // An unknown key is refused by the controller without asking.
        self.controller.forget(program.as_deref().unwrap_or(""));
    }

    fn notice(&self) -> Option<String> {
        self.controller.problem().map(|problem| match problem {
            Problem::Unavailable(detail) => with_detail(text("unavailable"), detail),
            Problem::Unconfirmed(detail) => with_detail(text("unconfirmed"), detail),
            Problem::InvalidReply => text("invalid-reply").to_owned(),
            Problem::InvalidSelection => text("invalid-selection").to_owned(),
            Problem::Refused(detail) => with_detail(text("desktop-problem"), detail),
        })
    }
}

fn with_detail(heading: &str, detail: &str) -> String {
    if detail.is_empty() {
        heading.to_owned()
    } else {
        format!("{heading} {detail}")
    }
}

impl Model for ScreenSharing {
    fn view(&self) -> View {
        let live = self.live();
        let snapshot = self.controller.snapshot();
        let remember = snapshot.is_some_and(|snapshot| snapshot.remember);
        let mut rows = vec![
            Row::text("explanation", text("explanation")),
            Row::group_heading("remember", text("remember-heading")),
            Row::button(
                "remember-switch",
                text(if remember {
                    "remember-is-on"
                } else {
                    "remember-is-off"
                }),
                live && !self.confirming,
            )
            .with_action(if remember { REMEMBER_OFF } else { REMEMBER_ON }),
            Row::text("remember-detail", text("remember-detail")),
        ];
        if snapshot.is_some_and(|snapshot| remember && !snapshot.programs.is_empty()) {
            // Both stand here before they are needed, so asking moves nothing.
            rows.extend([
                Row::button(REMEMBER_KEPT, text("remember-keep"), self.confirming).indented(),
                Row::button(
                    REMEMBER_OFF_CONFIRMED,
                    text("remember-forget-all"),
                    self.confirming,
                )
                .indented(),
            ]);
        }
        match snapshot {
            None => rows.push(Row::text(
                "programs",
                text(if self.controller.problem().is_some() {
                    "unreadable"
                } else {
                    "loading"
                }),
            )),
            Some(snapshot) if snapshot.programs.is_empty() => {
                if snapshot.remember {
                    rows.push(Row::text("programs", text("none")));
                }
            }
            Some(snapshot) => {
                rows.push(Row::group_heading("programs", text("programs-heading")));
                for row in &snapshot.programs {
                    let Some(token) = self.tokens.get(&row.program) else {
                        continue;
                    };
                    let id = format!("program:{token}");
                    rows.push(Row::heading(&id, row.label().to_owned()));
                    if !row.displays.is_empty() {
                        rows.push(Row::text(
                            &format!("{id}:displays"),
                            format("displays", &[("displays", &row.displays.join(", "))]),
                        ));
                    }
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
        let confirmed = std::mem::take(&mut self.confirming);
        match id.as_str() {
            REMEMBER_OFF if self.would_forget() => self.confirming = true,
            REMEMBER_OFF_CONFIRMED if confirmed => self.controller.set_remember(false),
            REMEMBER_ON => self.controller.set_remember(true),
            REMEMBER_OFF => self.controller.set_remember(false),
            "refresh" => self.controller.refresh(),
            other => {
                if let Some(key) = other.strip_prefix(FORGET) {
                    self.forget(key);
                }
            }
        }
        self.synchronize_tokens();
    }

    fn refresh(&mut self) {
        self.controller.refresh();
        self.synchronize_tokens();
        self.confirming &= self.would_forget();
    }

    /// Read as the page opens or comes back into view, by its own changes and by Refresh.
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}
