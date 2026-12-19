//! Transient UI state for one pairing operation. Presentation is supplied by
//! Settings' service catalog; language refresh never replaces this state.
use super::bluez::pairing::{Answer, Code, Kind, Prompt, RequestId};
use seeddesk_app_widgets::field::Field;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Field,
    Cancel,
    Reject,
    Accept,
}

pub struct Form {
    pub operation: u64,
    pub prompt: Option<Prompt>,
    pub field: Field,
    pub focus: Focus,
    pub awaiting: bool,
    pub revoked: bool,
    pub invalid_edit: bool,
    invalid_token: Option<(u64, u64)>,
}
impl Form {
    pub fn new(operation: u64) -> Self {
        Self {
            operation,
            prompt: None,
            field: Field::secret().with_limit(17),
            focus: Focus::Cancel,
            awaiting: false,
            revoked: false,
            invalid_edit: false,
            invalid_token: None,
        }
    }
    pub fn update(&mut self, prompt: Option<Prompt>) -> bool {
        if self.revoked
            || prompt
                .as_ref()
                .is_some_and(|p| p.id.operation != self.operation)
        {
            return false;
        }
        if self.prompt == prompt {
            return false;
        }
        if self.prompt.as_ref().map(|p| p.id) != prompt.as_ref().map(|p| p.id) {
            self.field.set("");
            self.invalid_edit = false;
            self.awaiting = false;
            self.focus = if prompt.as_ref().is_some_and(|p| p.kind.needs_input()) {
                Focus::Field
            } else {
                Focus::Cancel
            };
        }
        self.prompt = prompt;
        true
    }
    pub fn needs_input(&self) -> bool {
        !self.revoked
            && !self.awaiting
            && self.prompt.as_ref().is_some_and(|p| p.kind.needs_input())
    }
    pub fn compare(&self) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|p| matches!(p.kind, Kind::Compare(_)))
    }
    pub fn can_accept(&self) -> bool {
        if self.revoked || self.awaiting || self.invalid_edit {
            return false;
        }
        match self.prompt.as_ref().map(|p| &p.kind) {
            Some(Kind::Pin) => Code::pin(self.field.text()).is_some(),
            Some(Kind::Passkey) => Code::entered_passkey(self.field.text()).is_some(),
            Some(Kind::Compare(_)) => true,
            _ => false,
        }
    }
    /// Check the entire prospective insertion before Field can sanitize or
    /// truncate it. A rejected paste can never become a different valid PIN.
    pub fn insert(&mut self, value: &str) -> bool {
        if !self.needs_input() {
            return false;
        }
        let (start, end) = self.field.selection();
        let size = self.field.text().len() - (end - start) + value.len();
        let numeric = self
            .prompt
            .as_ref()
            .is_some_and(|p| matches!(p.kind, Kind::Passkey));
        let valid = size <= if numeric { 6 } else { 16 }
            && !value.chars().any(char::is_control)
            && (!numeric || value.bytes().all(|c| c.is_ascii_digit()));
        let was_invalid = self.invalid_edit;
        self.invalid_edit = !valid;
        self.invalid_token = (!valid).then(|| self.field.token());
        if !valid {
            return true;
        }
        self.field.insert(value) || was_invalid
    }
    pub fn edited(&mut self) {
        if self.invalid_token != Some(self.field.token()) {
            self.invalid_edit = false;
            self.invalid_token = None;
        }
    }
    pub fn answer(&mut self, accept: bool) -> Option<(RequestId, Answer)> {
        if self.revoked || self.awaiting {
            return None;
        }
        let prompt = self.prompt.as_ref()?;
        let answer = if !accept {
            if !self.compare() {
                return None;
            }
            Answer::Reject
        } else {
            if !self.can_accept() {
                return None;
            }
            match prompt.kind {
                Kind::Pin => Answer::Input(Code::pin(self.field.text())?),
                Kind::Passkey => Answer::Input(Code::entered_passkey(self.field.text())?),
                Kind::Compare(_) => Answer::Confirm,
                _ => return None,
            }
        };
        let id = prompt.id;
        self.awaiting = true;
        self.field.set("");
        self.prompt = None;
        self.focus = Focus::Cancel;
        Some((id, answer))
    }
    pub fn revoke(&mut self) {
        self.revoked = true;
        self.field.set("");
        self.prompt = None;
        self.awaiting = false;
        self.focus = Focus::Cancel;
        self.invalid_edit = false;
    }
    pub fn step_focus(&mut self, backwards: bool) {
        let mut targets = vec![];
        if self.needs_input() {
            targets.push(Focus::Field);
        }
        targets.push(Focus::Cancel);
        if self.compare() && !self.awaiting {
            targets.push(Focus::Reject);
        }
        if self.can_accept() {
            targets.push(Focus::Accept);
        }
        let current = targets
            .iter()
            .position(|focus| *focus == self.focus)
            .unwrap_or(0);
        let next = if backwards {
            (current + targets.len() - 1) % targets.len()
        } else {
            (current + 1) % targets.len()
        };
        self.focus = targets[next];
    }
}

#[cfg(test)]
#[path = "pair_form_tests.rs"]
mod tests;
