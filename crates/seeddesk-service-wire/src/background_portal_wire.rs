//! Background v2 data contracts describe requests and never authenticate them; authority comes from
//! broker attestation. Installed desktop files and X-Flatpak metadata are recipes, not evidence of
//! caller identity.
pub use crate::application_instance::DesktopApplicationInstance;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt};

pub const BACKGROUND_SERVICE: &str = "background";
pub const BACKGROUND_VERSION: u32 = 2;
pub const MAX_BACKGROUND_MESSAGE_BYTES: usize = 16 * 1024;
pub const MAX_BACKGROUND_REPLY_BYTES: usize = 64 * 1024;
pub const MAX_BACKGROUND_REQUEST_MILLIS: u64 = 120_000;
pub const MAX_BACKGROUND_PREFERENCES: usize = 32;
pub const MAX_BACKGROUND_OWNERS: usize = 32;
pub const MAX_BACKGROUND_PENDING: usize = 16;
pub const MAX_BACKGROUND_REASON_CHARS: usize = 256;
pub const MAX_BACKGROUND_STATUS_CHARS: usize = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackgroundValidationError;
impl fmt::Display for BackgroundValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid or oversized background data")
    }
}
impl std::error::Error for BackgroundValidationError {}

pub fn bounded_background_text(value: &str, chars: usize) -> bool {
    value.len() <= chars.saturating_mul(4)
        && value.chars().count() <= chars
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}
fn token(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|c| c.is_ascii_graphic())
}
fn checked(valid: bool) -> Result<(), BackgroundValidationError> {
    valid.then_some(()).ok_or(BackgroundValidationError)
}

/// A preference key, not an attestation. Deserializing it grants nothing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegisteredPrincipalId(String);
impl RegisteredPrincipalId {
    pub fn new(value: &str) -> Result<Self, BackgroundValidationError> {
        checked(
            !value.is_empty()
                && value.len() <= 256
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')),
        )?;
        Ok(Self(value.into()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for RegisteredPrincipalId {
    type Error = BackgroundValidationError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}
impl From<RegisteredPrincipalId> for String {
    fn from(value: RegisteredPrincipalId) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundPermission {
    #[default]
    Ask,
    Allow,
    Block,
}

/// Only the catalog's default Registered launch. No payload argv is executable.
/// The resolver compares this digest with the complete current validated spec.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredStartupRecipe {
    pub application_id: RegisteredPrincipalId,
    pub recipe_digest: String,
}
impl RegisteredStartupRecipe {
    pub fn new(
        application_id: RegisteredPrincipalId,
        recipe_digest: String,
    ) -> Result<Self, BackgroundValidationError> {
        let recipe = Self {
            application_id,
            recipe_digest,
        };
        recipe.validate()?;
        Ok(recipe)
    }
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        checked(
            self.recipe_digest.len() == 64
                && self
                    .recipe_digest
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedStartupEntry {
    pub principal: RegisteredPrincipalId,
    pub recipe: RegisteredStartupRecipe,
    /// A disabled owned entry is a durable veto, separate from XDG preferences.
    pub enabled: bool,
}
impl ManagedStartupEntry {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        self.recipe.validate()?;
        checked(self.principal == self.recipe.application_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundPreference {
    pub principal: RegisteredPrincipalId,
    pub permission: BackgroundPermission,
    pub startup: Option<ManagedStartupEntry>,
}
impl BackgroundPreference {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        if let Some(startup) = &self.startup {
            startup.validate()?;
            checked(
                startup.principal == self.principal
                    && (self.permission != BackgroundPermission::Block || !startup.enabled),
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundPreferences {
    pub revision: u64,
    pub records: Vec<BackgroundPreference>,
}
impl BackgroundPreferences {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        checked(self.records.len() <= MAX_BACKGROUND_PREFERENCES)?;
        let mut ids = BTreeSet::new();
        for record in &self.records {
            record.validate()?;
            checked(ids.insert(&record.principal))?;
        }
        Ok(())
    }
}

/// Authenticated process incarnations plus the public unique sender.
/// Integration constructs this from the broker origin, never from request JSON.
/// Each public helper owns one bus; its incarnation fences repeated unique names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundCallerScope {
    pub relay: BackgroundProcessIdentity,
    pub caller: BackgroundProcessIdentity,
    pub sender: String,
}
impl BackgroundCallerScope {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        self.relay.validate()?;
        self.caller.validate()?;
        checked(valid_background_sender(&self.sender))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundProcessIdentity {
    pub pid: u32,
    pub start_ticks: u64,
}
impl BackgroundProcessIdentity {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        checked(self.pid != 0 && self.start_ticks != 0)
    }
}

/// Safe retained data; only the non-serde verified policy wrapper grants access.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundOwner {
    pub principal: RegisteredPrincipalId,
    pub application_instance: DesktopApplicationInstance,
    pub scope: BackgroundCallerScope,
}
impl BackgroundOwner {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        self.scope.validate()?;
        checked(
            matches!(self.application_instance, DesktopApplicationInstance::Launch { serial } if serial != 0),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundRequest {
    pub service: String,
    pub version: u32,
    /// Protected relay's original public admission time, from the shared boot
    /// monotonic clock. Preserve it through queues; it is never app authority.
    /// Direct Settings calls use their separate local confirmation/deadline.
    #[serde(default)]
    pub issued_at_millis: Option<u64>,
    pub operation: BackgroundOperation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum BackgroundOperation {
    RequestBackground {
        sender: String,
        request_handle: String,
        parent_window: String,
        reason: Option<String>,
        autostart: bool,
        commandline: Option<Vec<String>>,
        dbus_activatable: bool,
    },
    SetStatus {
        sender: String,
        message: Option<String>,
    },
    Cancel {
        sender: String,
        request_handle: String,
    },
    OwnerLost {
        sender: String,
    },
    Settings {
        operation: BackgroundSettingsOperation,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BackgroundSettingsOperation {
    Snapshot,
    Revoke {
        principal: RegisteredPrincipalId,
        expected_revision: u64,
    },
    Forget {
        principal: RegisteredPrincipalId,
        expected_revision: u64,
    },
    RemoveStartup {
        principal: RegisteredPrincipalId,
        expected_revision: u64,
    },
    SetStartup {
        principal: RegisteredPrincipalId,
        expected_revision: u64,
        enabled: bool,
    },
}
impl BackgroundSettingsOperation {
    pub fn target(&self) -> Option<(&RegisteredPrincipalId, u64)> {
        match self {
            Self::Snapshot => None,
            Self::Revoke {
                principal,
                expected_revision,
            }
            | Self::Forget {
                principal,
                expected_revision,
            }
            | Self::RemoveStartup {
                principal,
                expected_revision,
            }
            | Self::SetStartup {
                principal,
                expected_revision,
                ..
            } => Some((principal, *expected_revision)),
        }
    }
}

pub fn valid_background_sender(sender: &str) -> bool {
    let Some(name) = sender.strip_prefix(':') else {
        return false;
    };
    token(sender, 128)
        && name.contains('.')
        && name.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
}

pub fn valid_background_commandline(command: &[String]) -> bool {
    !command.is_empty()
        && command.len() <= 32
        && command
            .iter()
            .all(|arg| arg.len() <= 1024 && !arg.chars().any(char::is_control))
        && !command[0].is_empty()
        && command.iter().map(String::len).sum::<usize>() <= 8192
}
impl BackgroundRequest {
    pub fn decode(body: &[u8]) -> Result<Self, BackgroundValidationError> {
        checked(body.len() <= MAX_BACKGROUND_MESSAGE_BYTES)?;
        let request: Self = serde_json::from_slice(body).map_err(|_| BackgroundValidationError)?;
        request.validate()?;
        Ok(request)
    }
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        checked(self.service == BACKGROUND_SERVICE && self.version == BACKGROUND_VERSION)?;
        match &self.operation {
            BackgroundOperation::RequestBackground {
                sender,
                request_handle,
                parent_window,
                reason,
                commandline,
                ..
            } => {
                checked(valid_background_sender(sender))?;
                checked(self.issued_at_millis.is_some())?;
                checked(
                    token(request_handle, 256)
                        && parent_window.len() <= 512
                        && !parent_window.chars().any(char::is_control)
                        && reason.as_ref().is_none_or(|s| {
                            bounded_background_text(s, MAX_BACKGROUND_REASON_CHARS)
                        })
                        && commandline
                            .as_ref()
                            .is_none_or(|c| valid_background_commandline(c)),
                )
            }
            BackgroundOperation::SetStatus { sender, message } => {
                checked(valid_background_sender(sender))?;
                checked(self.issued_at_millis.is_some())?;
                checked(
                    message
                        .as_ref()
                        .is_none_or(|s| bounded_background_text(s, MAX_BACKGROUND_STATUS_CHARS)),
                )
            }
            BackgroundOperation::Cancel {
                sender,
                request_handle,
            } => {
                checked(valid_background_sender(sender))?;
                checked(token(request_handle, 256))
            }
            BackgroundOperation::OwnerLost { sender } => checked(valid_background_sender(sender)),
            BackgroundOperation::Settings { .. } => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundStatus {
    pub message: String,
    /// Manual boot-monotonic time of this application report, never liveness.
    pub reported_at_millis: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundOwnerView {
    pub owner: BackgroundOwner,
    /// Cooperative permission only; says nothing about a running process.
    pub background: bool,
    pub status: Option<BackgroundStatus>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundSnapshot {
    pub revision: u64,
    pub preferences: Vec<BackgroundPreference>,
    pub owners: Vec<BackgroundOwnerView>,
}
impl BackgroundSnapshot {
    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        BackgroundPreferences {
            revision: self.revision,
            records: self.preferences.clone(),
        }
        .validate()?;
        checked(self.owners.len() <= MAX_BACKGROUND_OWNERS)?;
        let mut owners = BTreeSet::new();
        for view in &self.owners {
            view.owner.validate()?;
            checked(
                owners.insert(&view.owner)
                    && view.status.as_ref().is_none_or(|s| {
                        bounded_background_text(&s.message, MAX_BACKGROUND_STATUS_CHARS)
                    }),
            )?;
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum BackgroundReply {
    Background { background: bool, autostart: bool },
    StatusSet,
    Cancelled,
    NotAllowed,
    Invalid,
    Busy,
    Expired,
    Stale,
    Failed,
    Settings { snapshot: BackgroundSnapshot },
}
impl BackgroundReply {
    pub fn decode(body: &[u8]) -> Result<Self, BackgroundValidationError> {
        checked(body.len() <= MAX_BACKGROUND_REPLY_BYTES)?;
        let reply: Self = serde_json::from_slice(body).map_err(|_| BackgroundValidationError)?;
        if let Self::Settings { snapshot } = &reply {
            snapshot.validate()?;
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wire_rejects_wrong_service_unknown_fields_and_oversized_input() {
        let body = br#"{"service":"background","version":2,"issued_at_millis":0,"operation":{"method":"set_status","sender":":1.2","message":null}}"#;
        assert!(BackgroundRequest::decode(body).is_ok());
        assert!(BackgroundRequest::decode(&vec![b' '; MAX_BACKGROUND_MESSAGE_BYTES + 1]).is_err());
        let mut value: serde_json::Value = serde_json::from_slice(body).unwrap();
        value["principal"] = "forged".into();
        assert!(BackgroundRequest::decode(&serde_json::to_vec(&value).unwrap()).is_err());
        value.as_object_mut().unwrap().remove("principal");
        value["service"] = "other".into();
        assert!(BackgroundRequest::decode(&serde_json::to_vec(&value).unwrap()).is_err());
    }
    #[test]
    fn new_calls_require_original_time_but_cleanup_and_settings_do_not() {
        let mut request = BackgroundRequest {
            service: BACKGROUND_SERVICE.into(),
            version: BACKGROUND_VERSION,
            issued_at_millis: None,
            operation: BackgroundOperation::SetStatus {
                sender: ":1.2".into(),
                message: None,
            },
        };
        assert!(request.validate().is_err());
        request.issued_at_millis = Some(0);
        assert!(request.validate().is_ok());
        request.issued_at_millis = None;
        request.operation = BackgroundOperation::OwnerLost {
            sender: ":1.2".into(),
        };
        assert!(request.validate().is_ok());
        request.operation = BackgroundOperation::Cancel {
            sender: ":1.2".into(),
            request_handle: "/old".into(),
        };
        assert!(request.validate().is_ok());
        request.operation = BackgroundOperation::Settings {
            operation: BackgroundSettingsOperation::Snapshot,
        };
        assert!(request.validate().is_ok());
    }
    #[test]
    fn status_bounds_count_unicode_scalars_without_truncation() {
        assert!(bounded_background_text(&"🦀".repeat(96), 96));
        assert!(!bounded_background_text(&"🦀".repeat(97), 96));
        assert!(!bounded_background_text("working\nsecret", 96));
        assert!(!bounded_background_text("working\u{2028}secret", 96));
        assert!(!bounded_background_text("working\u{2029}secret", 96));
        assert!(bounded_background_text("", 96));
        assert!(!valid_background_commandline(&vec!["arg".into(); 33]));
        assert!(valid_background_sender(":1.2"));
        assert!(!valid_background_sender(":1.2/other"));
        assert!(!valid_background_sender(":1..2"));
    }
    #[test]
    fn preference_validation_rejects_duplicates_cross_principal_recipes_and_blocked_startup() {
        let principal = RegisteredPrincipalId::new("example.app").unwrap();
        let recipe = RegisteredStartupRecipe::new(principal.clone(), "a".repeat(64)).unwrap();
        let mut record = BackgroundPreference {
            principal: principal.clone(),
            permission: BackgroundPermission::Ask,
            startup: Some(ManagedStartupEntry {
                principal,
                recipe,
                enabled: true,
            }),
        };
        assert!(record.validate().is_ok());
        assert!(BackgroundPreferences {
            revision: 0,
            records: vec![record.clone(), record.clone()]
        }
        .validate()
        .is_err());
        record.permission = BackgroundPermission::Block;
        assert!(record.validate().is_err());
        record.startup.as_mut().unwrap().enabled = false;
        assert!(record.validate().is_ok());
        record.startup.as_mut().unwrap().recipe.application_id =
            RegisteredPrincipalId::new("other.app").unwrap();
        assert!(record.validate().is_err());
    }
}
