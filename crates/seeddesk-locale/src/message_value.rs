//! Provider replies are opaque and cannot forge a local template's RetryDisposition.
use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetryDisposition {
    #[default]
    Ordinary,
    Interrupted,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageValue {
    pub count: Option<u64>,
    pub key: Option<&'static str>,
    pub arguments: Box<[(String, String)]>,
    pub nested: Vec<(String, MessageValue)>,
    pub details: Box<[String]>,
    pub disposition: RetryDisposition,
    fallback: String,
}
impl MessageValue {
    pub fn template(key: &'static str, arguments: &[(&str, &str)]) -> Self {
        let mut fallback = key.to_owned();
        for (name, value) in arguments {
            fallback = fallback.replace(&format!("{{{name}}}"), value);
        }
        Self {
            count: None,
            key: Some(key),
            arguments: arguments
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            nested: Vec::new(),
            details: Box::default(),
            disposition: RetryDisposition::Ordinary,
            fallback,
        }
    }
    pub fn with_disposition(mut self, disposition: RetryDisposition) -> Self {
        self.disposition = disposition;
        self
    }
    pub fn with_raw_detail(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if !detail.is_empty() {
            self.fallback.push(' ');
            self.fallback.push_str(&detail);
            let mut details = self.details.into_vec();
            details.push(detail);
            self.details = details.into_boxed_slice();
        }
        self
    }
    pub fn with_context(self, key: &'static str) -> Self {
        if self.key.is_some() {
            self
        } else {
            Self::template(key, &[]).with_raw_detail(self.fallback)
        }
    }
    /// Retain the independently owned message and its source diagnostic form.
    pub fn with_message_argument(mut self, name: impl Into<String>, value: Self) -> Self {
        let name = name.into();
        self.fallback = self
            .fallback
            .replace(&format!("{{{name}}}"), value.as_str());
        let mut arguments = self.arguments.into_vec();
        arguments.retain(|(existing, _)| existing != &name);
        self.nested.retain(|(existing, _)| existing != &name);
        if value.key.is_some() {
            self.nested.push((name, value));
        } else {
            arguments.push((name, value.fallback));
        }
        self.arguments = arguments.into_boxed_slice();
        self
    }
    pub fn composed(key: &'static str, arguments: &[(&'static str, Self)]) -> Self {
        let mut result = Self::template(key, &[]);
        for (name, value) in arguments {
            result = result.with_message_argument(*name, value.clone());
        }
        result
    }
    /// The source-language diagnostic form, never a localized UI result.
    pub fn as_str(&self) -> &str {
        &self.fallback
    }
    pub fn is_template(&self, key: &str) -> bool {
        self.key == Some(key)
    }
}
impl Default for MessageValue {
    fn default() -> Self {
        String::new().into()
    }
}
impl From<String> for MessageValue {
    fn from(fallback: String) -> Self {
        Self {
            count: None,
            key: None,
            arguments: Box::default(),
            nested: Vec::new(),
            details: Box::default(),
            disposition: RetryDisposition::Ordinary,
            fallback,
        }
    }
}
impl From<&str> for MessageValue {
    fn from(value: &str) -> Self {
        value.to_owned().into()
    }
}
impl From<MessageValue> for String {
    fn from(value: MessageValue) -> Self {
        value.fallback
    }
}
impl std::ops::Deref for MessageValue {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl fmt::Display for MessageValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl PartialEq<str> for MessageValue {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}
impl PartialEq<&str> for MessageValue {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}
impl PartialEq<String> for MessageValue {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

pub type DeferredText = MessageValue;
pub fn deferred(key: &'static str, arguments: &[(&str, &str)]) -> MessageValue {
    MessageValue::template(key, arguments)
}
pub fn composed(key: &'static str, arguments: &[(&'static str, MessageValue)]) -> MessageValue {
    MessageValue::composed(key, arguments)
}
pub fn with_detail(key: &'static str, detail: impl Into<String>) -> MessageValue {
    deferred(key, &[]).with_raw_detail(detail)
}
pub fn deferred_with_raw_fallback(
    key: &'static str,
    name: &'static str,
    raw: &str,
    heading: &'static str,
) -> MessageValue {
    if raw.len() > 4096 {
        with_detail(heading, raw)
    } else {
        deferred(key, &[(name, raw)])
    }
}

impl From<&String> for MessageValue {
    fn from(value: &String) -> Self {
        value.clone().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opaque_words_do_not_acquire_the_meaning_of_an_explicit_transport_failure() {
        let key = "The connection was interrupted.";
        let failure = deferred(key, &[]).with_disposition(RetryDisposition::Interrupted);
        let opaque: MessageValue = key.into();
        assert_ne!(opaque, failure);
        assert_eq!(opaque.disposition, RetryDisposition::Ordinary);
    }
    #[test]
    fn nested_message_identity_and_independent_detail_survive_composition() {
        let reason =
            deferred("Refused by {service}.", &[("service", "example")]).with_raw_detail("opaque");
        let composed = composed("Could not save. {reason}", &[("reason", reason.clone())]);
        assert_eq!(composed.nested[0].1, reason);
        assert!(composed.arguments.is_empty());
        assert_eq!(
            composed.as_str(),
            "Could not save. Refused by example. opaque"
        );
    }
}
