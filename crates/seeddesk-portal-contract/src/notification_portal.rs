//! Content-only Notification portal v1 parsing. Admission, identity, lifetime
//! and delivery belong to the caller; parsing does not publish a notification.
//!
//! Unknown optional fields are ignored only after the entire body has passed
//! the same work, storage and descriptor bounds as the fields we understand.
//! Icons are names or in-memory PNG pixels: parsing never opens a path.

use std::collections::BTreeMap;

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::{
    dbus::{self, owned_value::OwnedValue, Message, MessageKind, Value},
    icon,
};
use serde::{Deserialize, Serialize};

pub mod wire;

pub const INTERFACE: &str = "org.freedesktop.portal.Notification";
pub const PATH: &str = "/org/freedesktop/portal/desktop";
pub const VERSION: u32 = 1;
pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.Notification">
  <method name="AddNotification"><arg type="s" name="id" direction="in"/><arg type="a{sv}" name="notification" direction="in"/></method>
  <method name="RemoveNotification"><arg type="s" name="id" direction="in"/></method>
  <signal name="ActionInvoked"><arg type="s" name="id"/><arg type="s" name="action"/><arg type="av" name="parameter"/></signal>
  <property name="version" type="u" access="read"/>
</interface>"#;

pub const MAX_ID_BYTES: usize = 256;
pub const MAX_TITLE_CHARS: usize = 256;
pub const MAX_BODY_CHARS: usize = 2048;
pub const MAX_ACTION_CHARS: usize = 128;
pub const MAX_BUTTONS: usize = 4;
pub const MAX_ICON_BYTES: usize = 1024 * 1024;
pub const MAX_ICON_EDGE: u32 = 128;
pub const SHELL_ICON_EDGE: u32 = 32;
pub const MAX_THEMED_NAMES: usize = 16;
pub const MAX_THEMED_NAME_BYTES: usize = 256;
pub const MAX_BODY_BYTES: usize = MAX_ICON_BYTES + 64 * 1024;
/// Leaves 16 KiB headroom for the authenticated route inside the 64 KiB relay packet.
pub const MAX_RETAINED_JSON_BYTES: usize = 48 * 1024;
const MAX_VALUES: usize = 4096;
const MAX_DEPTH: usize = 16;
const MAX_PROPERTIES: usize = 32;
const MAX_STRING_BYTES: usize = MAX_BODY_CHARS * 4;

pub fn version_property() -> Value {
    Value::Uint32(VERSION)
}

/// The string identifier has no relationship to a legacy numeric key. The
/// caller assigns any shell key separately and retains this exact string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "SavedNotification")]
pub struct Notification {
    id: String,
    presentation: Presentation,
    actions: Actions,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedNotification {
    id: String,
    presentation: Presentation,
    actions: Actions,
}

impl TryFrom<SavedNotification> for Notification {
    type Error = anyhow::Error;

    fn try_from(saved: SavedNotification) -> Result<Self> {
        let notification = Self {
            id: saved.id,
            presentation: saved.presentation,
            actions: saved.actions,
        };
        notification.validate()?;
        Ok(notification)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presentation {
    title: String,
    body: String,
    priority: Priority,
    icon: Option<PortalIcon>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
    Urgent,
}

/// Themed names are inert symbolic names, never filenames or lookup requests.
/// Pixels have already been decoded and fitted for the shell. Unsupported icon
/// kinds and undrawable PNGs produce no icon, without dropping the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum PortalIcon {
    Themed(Vec<String>),
    Pixels {
        width: u32,
        height: u32,
        pixels: Vec<[u8; 4]>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actions {
    default_action: Option<Action>,
    buttons: Vec<Button>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    name: String,
    target: Option<OwnedValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Button {
    label: String,
    action: Action,
}

impl Notification {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn presentation(&self) -> &Presentation {
        &self.presentation
    }
    pub fn actions(&self) -> &Actions {
        &self.actions
    }

    /// Revalidate a retained payload before admitting it from migrated state.
    /// Deserializing a Notification performs this same validation.
    pub fn validate(&self) -> Result<()> {
        validate_id(&self.id)?;
        ensure!(
            text(&self.presentation.title, MAX_TITLE_CHARS)? == self.presentation.title,
            "notification title is not normalized"
        );
        ensure!(
            text(&self.presentation.body, MAX_BODY_CHARS)? == self.presentation.body,
            "notification body is not normalized"
        );
        if let Some(icon) = &self.presentation.icon {
            icon.validate()?;
        }
        self.actions.validate()?;
        // All individual fields are already bounded, so this temporary encoding
        // is bounded even for a rejected aggregate. Admission never enlarges the
        // credential-bearing relay's packet budget.
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_RETAINED_JSON_BYTES,
            "normalized notification exceeds the aggregate content bound"
        );
        Ok(())
    }
}

impl Presentation {
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn priority(&self) -> Priority {
        self.priority
    }
    pub fn icon(&self) -> Option<&PortalIcon> {
        self.icon.as_ref()
    }
}

impl Actions {
    pub fn default_action(&self) -> Option<&Action> {
        self.default_action.as_ref()
    }
    pub fn buttons(&self) -> &[Button] {
        &self.buttons
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.buttons.len() <= MAX_BUTTONS,
            "too many notification buttons"
        );
        if let Some(action) = &self.default_action {
            action.validate()?;
        }
        for button in &self.buttons {
            ensure!(
                !button.label.is_empty() && text(&button.label, MAX_ACTION_CHARS)? == button.label,
                "notification button label is empty or not normalized"
            );
            button.action.validate()?;
        }
        Ok(())
    }
}

impl Action {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn target(&self) -> Option<&OwnedValue> {
        self.target.as_ref()
    }

    pub fn validate(&self) -> Result<()> {
        action_name(&self.name)?;
        if let Some(target) = &self.target {
            target.validate()?;
        }
        Ok(())
    }
}

impl Button {
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn action(&self) -> &Action {
        &self.action
    }
}

impl PortalIcon {
    fn validate(&self) -> Result<()> {
        match self {
            Self::Themed(names) => {
                ensure!(
                    !names.is_empty() && names.len() <= MAX_THEMED_NAMES,
                    "invalid notification icon name count"
                );
                for name in names {
                    themed_name(name)?;
                }
            }
            Self::Pixels {
                width,
                height,
                pixels,
            } => {
                ensure!(
                    *width > 0
                        && *height > 0
                        && *width <= SHELL_ICON_EDGE
                        && *height <= SHELL_ICON_EDGE,
                    "invalid fitted notification icon size"
                );
                ensure!(
                    pixels.len() == (*width as usize) * (*height as usize),
                    "invalid fitted notification icon pixels"
                );
            }
        }
        Ok(())
    }
}

/// Exactly AddNotification(s, a{sv}) -> (). No identity or policy is inferred.
/// The transport adapter must supply the actual attached descriptor count; even
/// descriptors not referenced by the body are forbidden in v1.
pub fn parse_add(message: &Message, attached_fd_count: usize) -> Result<Notification> {
    check_message(message, "AddNotification", attached_fd_count)?;
    let [Value::Str(id), properties] = message.body.as_slice() else {
        bail!("notification add requires a string and a dictionary of variants");
    };
    validate_id(id)?;
    let properties = dictionary(properties)?;
    let title = optional_text(&properties, "title", MAX_TITLE_CHARS)?.unwrap_or_default();
    let body = optional_text(&properties, "body", MAX_BODY_CHARS)?.unwrap_or_default();
    let priority = match properties.get("priority") {
        None => Priority::Normal,
        Some(Value::Str(value)) => match value.as_str() {
            "low" => Priority::Low,
            "normal" => Priority::Normal,
            "high" => Priority::High,
            "urgent" => Priority::Urgent,
            _ => bail!("invalid notification priority"),
        },
        _ => bail!("notification priority must be a string"),
    };
    let default_action = parse_action(&properties, "default-action", "default-action-target")?;
    let mut buttons = Vec::new();
    if let Some(value) = properties.get("buttons") {
        let Value::Array { element, items } = value else {
            bail!("notification buttons must be dictionaries");
        };
        ensure!(
            element == "a{sv}" && items.len() <= MAX_BUTTONS,
            "invalid notification button list"
        );
        for item in items {
            let properties = dictionary(item)?;
            let label = optional_text(&properties, "label", MAX_ACTION_CHARS)?
                .context("notification button has no label")?;
            let action = parse_action(&properties, "action", "target")?
                .context("notification button has no action")?;
            buttons.push(Button { label, action });
        }
    }
    let icon = properties
        .get("icon")
        .map(|value| parse_icon(value))
        .transpose()?
        .flatten();
    let notification = Notification {
        id: id.clone(),
        presentation: Presentation {
            title,
            body,
            priority,
            icon,
        },
        actions: Actions {
            default_action,
            buttons,
        },
    };
    notification.validate()?;
    Ok(notification)
}

/// Exactly RemoveNotification(s) -> (), retaining the caller's opaque ID.
/// The transport adapter must supply the actual attached descriptor count.
pub fn parse_remove(message: &Message, attached_fd_count: usize) -> Result<String> {
    check_message(message, "RemoveNotification", attached_fd_count)?;
    let [Value::Str(id)] = message.body.as_slice() else {
        bail!("notification remove requires one string");
    };
    validate_id(id)?;
    Ok(id.clone())
}

fn check_message(message: &Message, member: &str, attached_fd_count: usize) -> Result<()> {
    ensure!(
        message.kind == MessageKind::MethodCall
            && message.path.as_deref() == Some(PATH)
            && message.interface.as_deref() == Some(INTERFACE)
            && message.member.as_deref() == Some(member),
        "invalid notification method"
    );
    ensure!(
        attached_fd_count == 0,
        "notification v1 accepts no file descriptors"
    );
    let mut budget = Budget {
        bytes: MAX_BODY_BYTES,
        values: MAX_VALUES,
    };
    for value in &message.body {
        budget.scan(value, 0, false)?;
    }
    Ok(())
}

struct Budget {
    bytes: usize,
    values: usize,
}

impl Budget {
    fn take(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_sub(bytes)
            .context("notification exceeds its content budget")?;
        Ok(())
    }

    fn scan(&mut self, value: &Value, depth: usize, dictionary_entry: bool) -> Result<()> {
        ensure!(
            depth <= MAX_DEPTH,
            "notification exceeds its nesting budget"
        );
        self.values = self
            .values
            .checked_sub(1)
            .context("notification exceeds its value budget")?;
        self.take(16)?;
        match value {
            Value::UnixFd(_) => bail!("notification v1 accepts no descriptor values"),
            Value::Bytes(bytes) => self.take(bytes.len())?,
            Value::Str(value) | Value::ObjectPath(value) | Value::Signature(value) => {
                ensure!(
                    value.len() <= MAX_STRING_BYTES && !value.contains('\0'),
                    "notification string exceeds its bound"
                );
                self.take(value.len())?;
            }
            Value::Variant(value) => self.scan(value, depth + 1, false)?,
            Value::Struct(fields) => {
                ensure!(
                    !fields.is_empty() && fields.len() <= self.values,
                    "invalid notification structure"
                );
                for field in fields {
                    self.scan(field, depth + 1, false)?;
                }
            }
            Value::DictEntry(key, value) => {
                ensure!(
                    dictionary_entry,
                    "notification dictionary entry outside an array"
                );
                self.scan(key, depth + 1, false)?;
                self.scan(value, depth + 1, false)?;
            }
            Value::Array { element, items } => {
                ensure!(
                    element.len() < 255 && items.len() <= self.values,
                    "notification array exceeds its bound"
                );
                let signature = format!("a{element}");
                ensure!(
                    dbus::split_signature(&signature)?.len() == 1,
                    "invalid notification array type"
                );
                self.take(element.len())?;
                let is_dictionary = element.starts_with('{');
                if is_dictionary {
                    ensure!(
                        items.len() <= MAX_PROPERTIES,
                        "too many notification dictionary entries"
                    );
                }
                for (index, item) in items.iter().enumerate() {
                    self.scan(item, depth + 1, is_dictionary)?;
                    ensure!(
                        item.signature() == *element,
                        "notification array element has the wrong type"
                    );
                    if let Value::DictEntry(key, _) = item {
                        ensure!(!items[..index].iter().any(|entry| matches!(entry, Value::DictEntry(previous, _) if previous == key)), "duplicate notification dictionary key");
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn dictionary(value: &Value) -> Result<BTreeMap<&str, &Value>> {
    let Value::Array { element, items } = value else {
        bail!("notification property is not a dictionary");
    };
    ensure!(
        element == "{sv}" && items.len() <= MAX_PROPERTIES,
        "invalid notification dictionary"
    );
    let mut properties = BTreeMap::new();
    for item in items {
        let Value::DictEntry(key, value) = item else {
            bail!("invalid notification dictionary entry");
        };
        let (Value::Str(key), Value::Variant(value)) = (key.as_ref(), value.as_ref()) else {
            bail!("notification dictionary requires string keys and variant values");
        };
        ensure!(
            key.len() <= MAX_ACTION_CHARS && !properties.contains_key(key.as_str()),
            "invalid or duplicate notification property key"
        );
        properties.insert(key.as_str(), value.as_ref());
    }
    Ok(properties)
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        id.len() <= MAX_ID_BYTES && !id.contains('\0'),
        "notification identifier exceeds its byte bound"
    );
    Ok(())
}

fn optional_text(
    properties: &BTreeMap<&str, &Value>,
    key: &str,
    max: usize,
) -> Result<Option<String>> {
    match properties.get(key) {
        None => Ok(None),
        Some(Value::Str(value)) => text(value, max).map(Some),
        _ => bail!("notification text has the wrong type"),
    }
}

fn text(value: &str, max: usize) -> Result<String> {
    ensure!(
        value.len() <= max * 4 && value.chars().count() <= max,
        "notification text exceeds its bound"
    );
    let mut normalized = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\n' | '\r' | '\t') {
            normalized.push(' ');
        } else {
            ensure!(
                !character.is_control(),
                "notification text contains a control character"
            );
            normalized.push(character);
        }
    }
    Ok(normalized.trim().to_owned())
}

fn action_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= MAX_ACTION_CHARS * 4
            && value.chars().count() <= MAX_ACTION_CHARS
            && !value.chars().any(char::is_control),
        "invalid notification action name"
    );
    Ok(())
}

fn parse_action(
    properties: &BTreeMap<&str, &Value>,
    name_key: &str,
    target_key: &str,
) -> Result<Option<Action>> {
    let Some(value) = properties.get(name_key) else {
        ensure!(
            !properties.contains_key(target_key),
            "notification target has no action"
        );
        return Ok(None);
    };
    let Value::Str(name) = value else {
        bail!("notification action name must be a string");
    };
    action_name(name)?;
    let target = properties
        .get(target_key)
        .map(|value| OwnedValue::from_value(value))
        .transpose()?;
    Ok(Some(Action {
        name: name.clone(),
        target,
    }))
}

fn themed_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= MAX_THEMED_NAME_BYTES
            && value != "."
            && value != ".."
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')),
        "invalid notification themed icon name"
    );
    Ok(())
}

fn parse_icon(value: &Value) -> Result<Option<PortalIcon>> {
    if let Value::Str(name) = value {
        themed_name(name)?;
        return Ok(Some(PortalIcon::Themed(vec![name.clone()])));
    }
    let Value::Struct(fields) = value else {
        bail!("notification icon has the wrong type");
    };
    let [Value::Str(kind), Value::Variant(value)] = fields.as_slice() else {
        bail!("notification icon must be a serialized icon pair");
    };
    match kind.as_str() {
        "themed" => {
            let Value::Array { element, items } = value.as_ref() else {
                bail!("notification themed icon requires names");
            };
            ensure!(
                element == "s" && !items.is_empty() && items.len() <= MAX_THEMED_NAMES,
                "invalid notification themed icon names"
            );
            let mut names = Vec::new();
            for item in items {
                let Value::Str(name) = item else {
                    bail!("notification themed icon name is not a string");
                };
                themed_name(name)?;
                names.push(name.clone());
            }
            Ok(Some(PortalIcon::Themed(names)))
        }
        "bytes" => {
            let bytes = match value.as_ref() {
                Value::Bytes(bytes) => bytes.as_slice(),
                Value::Array { element, items } if element == "y" => {
                    let bytes = items
                        .iter()
                        .map(|value| match value {
                            Value::Byte(byte) => Ok(*byte),
                            _ => bail!("invalid notification icon byte"),
                        })
                        .collect::<Result<Vec<_>>>()?;
                    return png_icon(&bytes);
                }
                _ => bail!("notification byte icon requires a byte array"),
            };
            png_icon(bytes)
        }
        // Including serialized file icons: never perform I/O for these.
        _ => Ok(None),
    }
}

fn png_icon(bytes: &[u8]) -> Result<Option<PortalIcon>> {
    ensure!(
        bytes.len() <= MAX_ICON_BYTES,
        "notification icon exceeds its encoded byte bound"
    );
    // The shared decoder supports noninterlaced PNG, all standard colour types
    // and bit depths. Its pixel bound also bounds inflation before allocation.
    // Other formats, unsupported PNG forms and corrupt data have no icon.
    let Ok(bitmap) = icon::decode_png_with_max_pixels(bytes, u64::from(MAX_ICON_EDGE).pow(2))
    else {
        return Ok(None);
    };
    if bitmap.width > MAX_ICON_EDGE || bitmap.height > MAX_ICON_EDGE {
        return Ok(None);
    }
    let bitmap = bitmap.fitted(SHELL_ICON_EDGE);
    Ok((!bitmap.is_blank()).then_some(PortalIcon::Pixels {
        width: bitmap.width,
        height: bitmap.height,
        pixels: bitmap.pixels,
    }))
}

#[cfg(test)]
mod tests;
