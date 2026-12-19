//! Email v4 input and encoding. User content never becomes command syntax.
//!
//! The dispatcher validates the public envelope here before allocating a
//! request. Descriptors are owned by the requesting worker, not serialized
//! into generation state or replaced by caller-supplied path strings.

use super::{exact_dictionary, has_signature, option_token};
use crate::dbus::{Message, Value};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, os::fd::OwnedFd};

pub mod attachments;
pub mod custody;
pub mod messages;
mod native;
mod owned_directory;
pub mod publication;
pub mod service;
mod source_access;
pub mod wire;

pub const INTERFACE: &str = "org.freedesktop.portal.Email";
pub const VERSION: u32 = 4;
pub const INTROSPECTION: &str = service::INTROSPECTION;
pub const MAX_OPTIONS: usize = 32;
// The D-Bus connection accepts an eight-MiB message. These defensive bounds
// therefore exclude no field that the public transport could have delivered.
// Selected consumer transports check their own representability separately.
pub const MAX_FIELD_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = MAX_FIELD_BYTES;
pub const MAX_ADDRESS_BYTES: usize = MAX_FIELD_BYTES;
const MAX_RECIPIENTS: usize = MAX_FIELD_BYTES / 3; // shortest valid address: a@b
pub const MAX_ATTACHMENTS: usize = 16;
const MAX_ATTACHMENT_URI_BYTES: usize = 3 * 4096 + 7;
pub const MAX_URI_BYTES: usize =
    3 * MAX_FIELD_BYTES + 3 * MAX_ATTACHMENTS * MAX_ATTACHMENT_URI_BYTES + 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    Envelope,
    Options,
    Recipient,
    Subject,
    ContentLimit,
    TransportLimit,
    Parent,
    Token,
    Descriptor,
    Attachment,
}

/// Optional fields stay optional, including empty subject/body. No recipient
/// deduplication or normalization changes the ordered caller input.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fields {
    pub address: Option<String>,
    pub addresses: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
}

impl Fields {
    pub fn validate(&self) -> Result<(), Invalid> {
        let recipients = self
            .address
            .iter()
            .chain(&self.addresses)
            .chain(&self.cc)
            .chain(&self.bcc);
        let mut bytes = 0usize;
        for recipient in recipients {
            bytes = bytes
                .checked_add(recipient.len())
                .ok_or(Invalid::ContentLimit)?;
            if !valid_address(recipient) {
                return Err(Invalid::Recipient);
            }
        }
        if let Some(subject) = &self.subject {
            // Match the released frontend's character bound. CR is also
            // refused rather than becoming a header separator in a handler.
            if subject.contains(['\r', '\n', '\0']) || subject.chars().count() > 200 {
                return Err(Invalid::Subject);
            }
        }
        for text in self.subject.iter().chain(&self.body) {
            if text.len() > MAX_TEXT_BYTES || text.contains('\0') {
                return Err(Invalid::ContentLimit);
            }
            bytes = bytes.checked_add(text.len()).ok_or(Invalid::ContentLimit)?;
        }
        if bytes > MAX_FIELD_BYTES {
            return Err(Invalid::ContentLimit);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn mailto(&self, attachments: &[String]) -> Result<String, Invalid> {
        self.mailto_for_transport(attachments, MAX_URI_BYTES)
    }

    /// A mediated file URI is encoded as one mailto query value. The selected
    /// transport supplies its actual URI-byte budget, including any headroom
    /// needed by its enclosing message. Oversize content is never truncated.
    pub fn mailto_for_transport(
        &self,
        attachments: &[String],
        maximum: usize,
    ) -> Result<String, Invalid> {
        self.validate()?;
        if attachments.len() > MAX_ATTACHMENTS
            || attachments.iter().any(|uri| !valid_attachment_uri(uri))
        {
            return Err(Invalid::Attachment);
        }
        let maximum = maximum.min(MAX_URI_BYTES);
        let mut length = 0usize;
        self.visit_mailto(attachments, |part| {
            let remaining = maximum.checked_sub(length).ok_or(Invalid::TransportLimit)?;
            let additional = match part {
                UriPart::Literal(literal) => literal.len(),
                UriPart::Encoded(bytes) => bytes.iter().try_fold(0usize, |size, byte| {
                    size.checked_add(if unreserved(*byte) { 1 } else { 3 })
                        .filter(|size| *size <= remaining)
                        .ok_or(Invalid::TransportLimit)
                })?,
            };
            length = length
                .checked_add(additional)
                .filter(|size| *size <= maximum)
                .ok_or(Invalid::TransportLimit)?;
            Ok(())
        })?;
        // Allocation happens only after the complete grammar fits. Both passes
        // use the same visitor, so counting cannot omit a field or separator.
        let mut uri = String::with_capacity(length);
        self.visit_mailto(attachments, |part| {
            match part {
                UriPart::Literal(literal) => uri.push_str(literal),
                UriPart::Encoded(bytes) => append_encoded(&mut uri, bytes),
            }
            Ok(())
        })?;
        debug_assert_eq!(length, uri.len());
        Ok(uri)
    }

    fn visit_mailto(
        &self,
        attachments: &[String],
        mut emit: impl FnMut(UriPart<'_>) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        use UriPart::{Encoded, Literal};
        emit(Literal("mailto:"))?;
        for (index, address) in self.address.iter().chain(&self.addresses).enumerate() {
            if index != 0 {
                emit(Literal(","))?;
            }
            emit(Encoded(address.as_bytes()))?;
        }
        let mut separator = "?";
        for (name, recipients) in [("cc=", &self.cc), ("bcc=", &self.bcc)] {
            if !recipients.is_empty() {
                emit(Literal(separator))?;
                separator = "&";
                emit(Literal(name))?;
                for (index, recipient) in recipients.iter().enumerate() {
                    if index != 0 {
                        emit(Literal(","))?;
                    }
                    emit(Encoded(recipient.as_bytes()))?;
                }
            }
        }
        for (name, value) in [
            ("subject=", self.subject.as_deref()),
            ("body=", self.body.as_deref()),
        ] {
            if let Some(value) = value {
                emit(Literal(separator))?;
                separator = "&";
                emit(Literal(name))?;
                emit(Encoded(value.as_bytes()))?;
            }
        }
        for attachment in attachments {
            emit(Literal(separator))?;
            separator = "&";
            emit(Literal("attachment="))?;
            emit(Encoded(attachment.as_bytes()))?;
        }
        Ok(())
    }
}

enum UriPart<'a> {
    Literal(&'static str),
    Encoded(&'a [u8]),
}

pub struct Input {
    pub handle_token: String,
    pub parent: String,
    pub fields: Fields,
    pub activation_token: Option<String>,
    pub attachments: Vec<OwnedFd>,
}

impl Input {
    /// Attachment count is a precondition, never a best-effort subset.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mailto(&self, attachment_uris: &[String]) -> Result<String, Invalid> {
        self.mailto_for_transport(attachment_uris, MAX_URI_BYTES)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn mailto_for_transport(
        &self,
        attachment_uris: &[String],
        maximum: usize,
    ) -> Result<String, Invalid> {
        if attachment_uris.len() != self.attachments.len() {
            return Err(Invalid::Attachment);
        }
        self.fields.mailto_for_transport(attachment_uris, maximum)
    }
}

pub fn parse(call: &Message) -> Result<Input, Invalid> {
    if call.kind != crate::dbus::MessageKind::MethodCall
        || call.path.as_deref() != Some(super::PORTAL_PATH)
        || !call.is(INTERFACE, "ComposeEmail")
        || !has_signature(call, "sa{sv}")
    {
        return Err(Invalid::Envelope);
    }
    let Value::Str(parent) = &call.body[0] else {
        return Err(Invalid::Envelope);
    };
    if parent.len() > 512
        || parent.chars().any(char::is_control)
        || (!parent.is_empty() && !parent.starts_with("wayland:") && !parent.starts_with("x11:"))
    {
        return Err(Invalid::Parent);
    }
    let options = exact_dictionary(call.body.get(1)).ok_or(Invalid::Options)?;
    if options.as_array().is_none_or(|items| items.len() > MAX_OPTIONS)
        // The public interface takes descriptors, not an unmediated legacy
        // path list. Refuse rather than opening a draft without its files.
        || options.entry("attachments").is_some()
    {
        return Err(Invalid::Options);
    }
    let fields = Fields {
        address: optional_text(options, "address")?,
        addresses: addresses(options, "addresses")?,
        cc: addresses(options, "cc")?,
        bcc: addresses(options, "bcc")?,
        subject: optional_text(options, "subject")?,
        body: optional_text(options, "body")?,
    };
    fields.validate()?;
    let activation_token = optional_text(options, "activation_token")?;
    if activation_token.as_ref().is_some_and(|token| {
        token.is_empty() || token.len() > 512 || token.chars().any(char::is_control)
    }) {
        return Err(Invalid::Token);
    }
    let handle_token = option_token(options, "handle_token").map_err(|()| Invalid::Token)?;
    let indices = match options.entry("attachment_fds") {
        None => &[][..],
        Some(Value::Array { element, items })
            if element == "h" && items.len() <= MAX_ATTACHMENTS =>
        {
            items.as_slice()
        }
        Some(_) => return Err(Invalid::Descriptor),
    };
    let mut attachments = Vec::with_capacity(indices.len());
    let mut used = BTreeSet::new();
    for index in indices {
        let Value::UnixFd(index) = index else {
            return Err(Invalid::Descriptor);
        };
        used.insert(*index);
        attachments.push(call.unix_fd(*index).map_err(|_| Invalid::Descriptor)?);
    }
    // Repeated indices preserve repeated attachments. Extra, unreferenced
    // descriptor capabilities are rejected rather than retained accidentally.
    if used.len() != call.unix_fd_count() {
        return Err(Invalid::Descriptor);
    }
    Ok(Input {
        handle_token,
        parent: parent.clone(),
        fields,
        activation_token,
        attachments,
    })
}

fn optional_text(options: &Value, key: &str) -> Result<Option<String>, Invalid> {
    match options.entry(key) {
        None => Ok(None),
        Some(Value::Str(value)) if value.len() <= MAX_TEXT_BYTES => Ok(Some(value.clone())),
        Some(_) => Err(Invalid::Options),
    }
}

fn addresses(options: &Value, key: &str) -> Result<Vec<String>, Invalid> {
    match options.entry(key) {
        None => Ok(Vec::new()),
        Some(Value::Array { element, items })
            if element == "s" && items.len() <= MAX_RECIPIENTS =>
        {
            items
                .iter()
                .map(|item| match item {
                    Value::Str(address) if address.len() <= MAX_ADDRESS_BYTES => {
                        Ok(address.clone())
                    }
                    _ => Err(Invalid::Recipient),
                })
                .collect()
        }
        Some(_) => Err(Invalid::Options),
    }
}

/// HTML email syntax used by the public portal. Validation never rewrites a
/// local part, converts Unicode domains or accepts a display-name list.
fn valid_address(address: &str) -> bool {
    if address.len() > MAX_ADDRESS_BYTES {
        return false;
    }
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'!'
                        | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'/'
                        | b'='
                        | b'?'
                        | b'^'
                        | b'_'
                        | b'\x60'
                        | b'{'
                        | b'|'
                        | b'}'
                        | b'~'
                        | b'-'
                )
        })
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn valid_attachment_uri(uri: &str) -> bool {
    if !uri.starts_with("file:///") || uri.len() > MAX_ATTACHMENT_URI_BYTES {
        return false;
    }
    let bytes = uri.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let b = bytes[index];
        if b == b'%' {
            if bytes.get(index + 1).is_none_or(|b| !b.is_ascii_hexdigit())
                || bytes.get(index + 2).is_none_or(|b| !b.is_ascii_hexdigit())
            {
                return false;
            }
            index += 3;
        } else if b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'.' | b'_' | b'~')
        {
            index += 1;
        } else {
            return false;
        }
    }
    true
}

fn append_encoded(output: &mut String, bytes: &[u8]) {
    use std::fmt::Write as _;
    for byte in bytes {
        if unreserved(*byte) {
            output.push(char::from(*byte));
        } else {
            write!(output, "%{byte:02X}").expect("a String write cannot fail");
        }
    }
}

fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

#[cfg(test)]
#[path = "email_compose_tests.rs"]
mod tests;
