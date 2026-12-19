//! A message the person reads that may be owned interface text, retained so
//! that it follows a change of language, or opaque text kept exactly as it
//! came: one presentation slot for every catalog's messages.
use crate::regional;
use seeddesk_locale::messages::{MessagePart, OwnedMessage};

fn render(message: &OwnedMessage) -> String {
    regional::render_message(message).expect("validated retained message")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presented {
    pub text: String,
    pub message: Option<OwnedMessage>,
    pub detail: Option<String>,
    pub parts: Vec<MessagePart>,
}
impl From<OwnedMessage> for Presented {
    fn from(message: OwnedMessage) -> Self {
        Self {
            text: render(&message),
            message: Some(message),
            detail: None,
            parts: Vec::new(),
        }
    }
}
impl From<String> for Presented {
    fn from(text: String) -> Self {
        Self {
            text,
            message: None,
            detail: None,
            parts: Vec::new(),
        }
    }
}
impl From<&str> for Presented {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
impl From<&String> for Presented {
    fn from(text: &String) -> Self {
        text.clone().into()
    }
}

impl Presented {
    pub fn from_parts(parts: Vec<MessagePart>) -> Self {
        let (message, detail) = match parts.first() {
            Some(MessagePart::Owned { message, detail }) => (
                Some(message.clone()),
                (!detail.is_empty()).then(|| detail.clone()),
            ),
            _ => (None, None),
        };
        let text =
            seeddesk_locale::messages::render_parts(&parts, regional::preferences().language)
                .expect("validated message parts");
        Self {
            text,
            message,
            detail,
            parts,
        }
    }
    pub fn into_parts(self) -> Vec<MessagePart> {
        if !self.parts.is_empty() {
            return self.parts;
        }
        vec![match self.message {
            Some(message) => MessagePart::Owned {
                message,
                detail: self.detail.unwrap_or_default(),
            },
            None => MessagePart::Raw(self.text),
        }]
    }
    pub fn display(&self) -> String {
        seeddesk_locale::messages::render_parts(
            &self.clone().into_parts(),
            regional::preferences().language,
        )
        .expect("validated message parts")
    }
    pub fn with_raw_prefix(mut self, prefix: String) -> Self {
        if !self.parts.is_empty() {
            match self.parts.first_mut() {
                Some(MessagePart::Owned { detail, .. }) => {
                    *detail = if detail.is_empty() {
                        prefix
                    } else {
                        format!("{prefix}\n{detail}")
                    };
                }
                _ => self.parts.insert(0, MessagePart::Raw(prefix)),
            }
            return Self::from_parts(self.parts);
        }
        let detail = self
            .detail
            .take()
            .map_or_else(|| prefix.clone(), |detail| format!("{prefix}\n{detail}"));
        if let Some(message) = self.message.take() {
            Self::with_detail(message.clone(), detail)
        } else {
            format!("{}\n{}", detail, self.text).into()
        }
    }
    pub fn with_detail(message: OwnedMessage, detail: String) -> Self {
        let text = MessagePart::Owned {
            message: message.clone(),
            detail: detail.clone(),
        }
        .render(regional::preferences().language)
        .expect("validated message detail");
        Self {
            text,
            message: Some(message),
            detail: Some(detail),
            parts: Vec::new(),
        }
    }
}
