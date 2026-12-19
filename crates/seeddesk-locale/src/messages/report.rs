//! Flat retained reports preserve owned messages and opaque detail independently.
/// One independently rendered part of a retained report. Owned messages keep
/// their identity; their separate detail and raw parts remain opaque bytes.
/// Reports are flat, so their length never becomes message nesting depth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessagePart {
    Owned {
        message: super::OwnedMessage,
        detail: String,
    },
    Raw(String),
}

impl MessagePart {
    /// Render this part without interpreting its raw detail or raw text.
    pub fn render(&self, language: crate::Language) -> Result<String, String> {
        match self {
            Self::Owned { message, detail } => render_owned(message, detail, language),
            Self::Raw(text) => Ok(text.clone()),
        }
    }
}

pub fn render_owned(
    message: &super::OwnedMessage,
    detail: &str,
    language: crate::Language,
) -> Result<String, String> {
    let mut shown = message.render(language)?;
    if !detail.is_empty() {
        shown.push('\n');
        shown.push_str(detail);
    }
    Ok(shown)
}

/// Render each part independently in one language, joining them only with a
/// newline. No joined text or opaque detail enters the bounded formatter.
pub fn render_parts(parts: &[MessagePart], language: crate::Language) -> Result<String, String> {
    let mut shown = String::new();
    for (index, part) in parts.iter().enumerate() {
        let rendered = part.render(language)?;
        if index > 0 {
            shown.push('\n');
        }
        shown.push_str(&rendered);
    }
    Ok(shown)
}
