//! A single locally initiated pairing conversation. The owner and exported
//! object belong to one fresh bus connection, never a reused device-path lease.
use super::AGENT_INTERFACE;
use seeddesk_app_services::dbus::{Message, Value, MESSAGE_TYPE_METHOD_CALL};

pub const CAPABILITY: &str = "KeyboardDisplay";
const REJECTED: &str = "org.bluez.Error.Rejected";
const CANCELED: &str = "org.bluez.Error.Canceled";

/// Pairing material is transient and never debug-formatted as user content.
#[derive(Clone, PartialEq, Eq)]
pub struct Code(String);
impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Code([private])")
    }
}
impl Code {
    pub fn pin(value: &str) -> Option<Self> {
        (!value.is_empty() && value.len() <= 16 && !value.chars().any(char::is_control))
            .then(|| Self(value.to_owned()))
    }
    pub fn entered_passkey(value: &str) -> Option<Self> {
        (!value.is_empty() && value.len() <= 6 && value.bytes().all(|c| c.is_ascii_digit()))
            .then(|| Self(value.to_owned()))
    }
    pub fn number(value: u32) -> Option<Self> {
        (value <= 999_999).then(|| Self(format!("{value:06}")))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestId {
    pub operation: u64,
    pub serial: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Pin,
    Passkey,
    Compare(Code),
    DisplayPin(Code),
    DisplayPasskey { code: Code, entered: u16 },
}
impl Kind {
    pub fn needs_input(&self) -> bool {
        matches!(self, Self::Pin | Self::Passkey)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub id: RequestId,
    pub kind: Kind,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Input(Code),
    Confirm,
    Reject,
}

pub struct Dispatch {
    pub reply: Option<Message>,
    pub changed: bool,
    pub released: bool,
    pub canceled: bool,
}

/// Own at most one pending method reply. A local request ID cannot authenticate
/// a wire callback; the fresh connection and operation-specific object do that.
pub struct Conversation {
    pub operation: u64,
    pub owner: String,
    pub device: String,
    pub path: String,
    pub prompt: Option<Prompt>,
    pending: Option<Message>,
    seen: std::collections::VecDeque<u32>,
    ended: bool,
}
impl Conversation {
    pub fn new(operation: u64, owner: String, device: String) -> Self {
        Self {
            operation,
            owner,
            device,
            path: format!("/org/seeddesk/settings/bluetooth/pair_{operation}"),
            prompt: None,
            pending: None,
            seen: Default::default(),
            ended: false,
        }
    }
    pub fn handle(&mut self, call: Message) -> Dispatch {
        let mut result = Dispatch {
            reply: None,
            changed: false,
            released: false,
            canceled: false,
        };
        if call.kind != MESSAGE_TYPE_METHOD_CALL {
            return result;
        }
        if call.path.as_deref() != Some(self.path.as_str()) {
            result.reply = Some(refuse(&call));
            return result;
        }
        if call.addressed() == ("org.freedesktop.DBus.Introspectable", "Introspect")
            && call.body.is_empty()
        {
            let mut reply = Message::reply_to(&call);
            reply.body = vec![Value::Str(super::agent::INTROSPECTION.into())];
            result.reply = Some(reply);
            return result;
        }
        if call.sender.as_deref() != Some(self.owner.as_str())
            || !self.owner.starts_with(':')
            || call.interface.as_deref() != Some(AGENT_INTERFACE)
        {
            result.reply = Some(refuse(&call));
            return result;
        }
        // Duplicated delivery cannot submit, replace or answer a request twice.
        if self.seen.contains(&call.serial) {
            return result;
        }
        if self.seen.len() == 64 || call.serial == 0 {
            self.cancel();
            result.reply = Some(refuse(&call));
            result.changed = true;
            result.released = true;
            return result;
        }
        self.seen.push_back(call.serial);
        let member = call.member.as_deref().unwrap_or_default();
        if matches!(member, "Cancel" | "Release") && call.body.is_empty() {
            result.reply = Some(Message::reply_to(&call));
            result.changed = self.prompt.take().is_some();
            self.pending = None;
            self.ended = true;
            result.released = member == "Release";
            result.canceled = member == "Cancel";
            return result;
        }
        if self.ended
            || !matches!(call.body.first(), Some(Value::ObjectPath(device)) if device == &self.device)
        {
            result.reply = Some(refuse(&call));
            return result;
        }
        let kind = match (member, call.body.as_slice()) {
            ("RequestPinCode", [_]) => Some(Kind::Pin),
            ("RequestPasskey", [_]) => Some(Kind::Passkey),
            ("RequestConfirmation", [_, Value::U32(value)]) => {
                Code::number(*value).map(Kind::Compare)
            }
            ("DisplayPinCode", [_, Value::Str(value)])
                if value.len() == 6 && value.bytes().all(|c| c.is_ascii_digit()) =>
            {
                Some(Kind::DisplayPin(Code(value.clone())))
            }
            ("DisplayPasskey", [_, Value::U32(value), Value::U16(entered)]) => Code::number(*value)
                .map(|code| Kind::DisplayPasskey {
                    code,
                    entered: (*entered).min(6),
                }),
            // Incoming pairing and service permissions are separate decisions;
            // initiating Pair is never an authorization for either one.
            _ => None,
        };
        let Some(kind) = kind else {
            result.reply = Some(refuse(&call));
            return result;
        };
        if self.pending.is_some() {
            result.reply = Some(refuse(&call));
            return result;
        }
        let display = matches!(kind, Kind::DisplayPin(_) | Kind::DisplayPasskey { .. });
        if !display && !call.expects_reply() {
            return result;
        }
        let id = if display {
            self.prompt
                .as_ref()
                .filter(|p| matches!(p.kind, Kind::DisplayPin(_) | Kind::DisplayPasskey { .. }))
                .map(|p| p.id)
        } else {
            None
        }
        .unwrap_or(RequestId {
            operation: self.operation,
            serial: call.serial,
        });
        let prompt = Prompt { id, kind };
        result.changed = self.prompt.as_ref() != Some(&prompt);
        self.prompt = Some(prompt);
        if display {
            result.reply = Some(Message::reply_to(&call));
        } else {
            self.pending = Some(call);
        }
        result
    }
    pub fn respond(&mut self, id: RequestId, answer: Answer) -> Option<Message> {
        if self.ended || self.prompt.as_ref()?.id != id {
            return None;
        }
        let prompt = self.prompt.as_ref()?;
        let call = self.pending.as_ref()?;
        let mut reply = Message::reply_to(call);
        match (&prompt.kind, answer) {
            (_, Answer::Reject) => reply = refuse(call),
            (Kind::Compare(_), Answer::Confirm) => {}
            (Kind::Pin, Answer::Input(code)) if Code::pin(code.as_str()).is_some() => {
                reply.body = vec![Value::Str(code.0)]
            }
            (Kind::Passkey, Answer::Input(code))
                if Code::entered_passkey(code.as_str()).is_some() =>
            {
                reply.body = vec![Value::U32(code.0.parse().ok()?)]
            }
            _ => return None,
        }
        self.pending = None;
        self.prompt = None;
        Some(reply)
    }
    pub fn cancel(&mut self) -> Option<Message> {
        self.ended = true;
        self.prompt = None;
        self.pending
            .take()
            .map(|call| Message::error_to(&call, CANCELED, "Pairing was canceled"))
    }
}
fn refuse(call: &Message) -> Message {
    Message::error_to(call, REJECTED, "This pairing request is not accepted")
}

#[cfg(test)]
#[path = "pairing_tests.rs"]
mod tests;
