//! Bounded Camera policy and Settings messages. Identity comes from broker
//! authentication, never from these payloads. Permission is not frame delivery.
use serde::{Deserialize, Serialize};

pub const CAMERA_SERVICE: &str = "camera";
pub const CAMERA_SETTINGS_SERVICE: &str = "camera_settings";
pub const CAMERA_WIRE_VERSION: u32 = 1;
pub const CAMERA_VERSION: u32 = 1;
pub const MAX_CAMERA_REQUESTS: usize = 16;
pub const MAX_CAMERA_GRANTS: usize = 32;
pub const MAX_CAMERA_REMOTES: usize = 16;
pub const MAX_CAMERA_OWNER_REMOTES: usize = 4;
pub const MAX_CAMERA_PREFERENCES: usize = 128;
pub const MAX_CAMERA_TEXT_BYTES: usize = 256;
pub const MAX_CAMERA_MESSAGE_BYTES: usize = 60 * 1024;
pub const MAX_CAMERA_PREFERENCE_BYTES: usize = 24 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraPermission {
    #[default]
    Ask,
    Allow,
    Block,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraBackendStatus {
    #[default]
    Unavailable,
    NoCamera,
    Ready,
    /// The host's media services started before their camera policy could be
    /// verified for them; logging out and back in once makes it available.
    NewLoginNeeded,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraError {
    InvalidArgument,
    NotAllowed,
    Cancelled,
    Denied,
    BackendUnavailable,
    NoCamera,
    LimitReached,
    PersistenceFailed,
    Stale,
    /// As [`CameraBackendStatus::NewLoginNeeded`].
    NewLoginNeeded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraPermissionEntry {
    pub principal: String,
    pub label: String,
    pub permission: CameraPermission,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraPreferences {
    pub entries: Vec<CameraPermissionEntry>,
}
impl CameraPreferences {
    pub fn validate(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= MAX_CAMERA_PREFERENCE_BYTES)
            && self.entries.len() <= MAX_CAMERA_PREFERENCES
            && self.entries.iter().enumerate().all(|(i, e)| {
                valid_camera_id(&e.principal)
                    && valid_camera_text(&e.label)
                    && e.permission != CameraPermission::Ask
                    && !self.entries[..i].iter().any(|p| p.principal == e.principal)
            })
    }
    pub fn permission(&self, principal: Option<&str>) -> CameraPermission {
        principal
            .and_then(|id| self.entries.iter().find(|e| e.principal == id))
            .map_or(CameraPermission::Ask, |e| e.permission)
    }
}
/// Descriptive runtime caller incarnation. This is never permission authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraCallerIdentity {
    pub pid: u32,
    pub start_ticks: u64,
}
impl CameraCallerIdentity {
    pub fn validate(&self) -> bool {
        self.pid != 0 && self.start_ticks != 0
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraGrantView {
    #[serde(default)]
    pub caller: Option<CameraCallerIdentity>,
    pub id: u64,
    pub principal: Option<String>,
    pub label: String,
    pub remote_count: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraSnapshot {
    #[serde(default)]
    pub persistence: CameraPersistenceStatus,
    pub revision: u64,
    pub backend: CameraBackendStatus,
    pub present: bool,
    pub entries: Vec<CameraPermissionEntry>,
    pub grants: Vec<CameraGrantView>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraPersistenceStatus {
    #[default]
    Saved,
    Saving,
    Failed {
        principal: String,
        previous: CameraPermission,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraSettingsCommand {
    Snapshot,
    SetPermission {
        principal: String,
        permission: CameraPermission,
    },
    Forget {
        principal: String,
    },
    Stop {
        grant: u64,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraSettingsRequest {
    pub service: String,
    pub version: u32,
    pub command: CameraSettingsCommand,
}
impl CameraSettingsRequest {
    pub fn new(command: CameraSettingsCommand) -> Self {
        Self {
            service: CAMERA_SETTINGS_SERVICE.into(),
            version: CAMERA_WIRE_VERSION,
            command,
        }
    }
    pub fn validate(&self) -> bool {
        self.service == CAMERA_SETTINGS_SERVICE
            && self.version == CAMERA_WIRE_VERSION
            && match &self.command {
                CameraSettingsCommand::Snapshot => true,
                CameraSettingsCommand::SetPermission { principal, .. }
                | CameraSettingsCommand::Forget { principal } => valid_camera_id(principal),
                CameraSettingsCommand::Stop { grant } => *grant != 0,
            }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraSettingsResult {
    Pending { snapshot: CameraSnapshot },
    Snapshot { snapshot: CameraSnapshot },
    Changed { snapshot: CameraSnapshot },
    Refused { reason: CameraError },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraSettingsReply {
    pub version: u32,
    pub result: CameraSettingsResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraConsentChoice {
    AllowForRun,
    RememberAllow,
    Deny,
    RememberBlock,
    ConfirmChange,
    CancelChange,
}
impl CameraConsentChoice {
    pub const fn action_id(self) -> &'static str {
        match self {
            Self::AllowForRun => "camera.allow_for_run",
            Self::RememberAllow => "camera.remember_allow",
            Self::Deny => "camera.deny",
            Self::RememberBlock => "camera.remember_block",
            Self::ConfirmChange => "camera.confirm_change",
            Self::CancelChange => "camera.cancel_change",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraConsentView {
    #[serde(default)]
    pub purpose: CameraConsentPurpose,
    pub request: u64,
    pub caller_display: String,
    pub principal: Option<String>,
    pub choices: Vec<CameraConsentChoice>,
    pub revision: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraOpenTicket {
    pub id: u64,
    pub grant: u64,
    pub revision: u64,
    pub backend_epoch: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraCall {
    Access {
        sender: String,
        request_handle: String,
    },
    Cancel {
        sender: String,
        request_handle: String,
    },
    OwnerLost {
        sender: String,
    },
    AuthorizeOpen {
        sender: String,
    },
    AbortOpen {
        sender: String,
        ticket: CameraOpenTicket,
    },
    CommitRemote {
        sender: String,
        ticket: CameraOpenTicket,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraRequest {
    pub service: String,
    pub version: u32,
    pub call: CameraCall,
}
impl CameraRequest {
    pub fn new(call: CameraCall) -> Self {
        Self {
            service: CAMERA_SERVICE.into(),
            version: CAMERA_WIRE_VERSION,
            call,
        }
    }
    pub fn validate(&self) -> bool {
        self.service == CAMERA_SERVICE
            && self.version == CAMERA_WIRE_VERSION
            && match &self.call {
                CameraCall::Access {
                    sender,
                    request_handle,
                }
                | CameraCall::Cancel {
                    sender,
                    request_handle,
                } => valid_camera_handle(sender, request_handle),
                CameraCall::OwnerLost { sender } | CameraCall::AuthorizeOpen { sender } => {
                    valid_camera_sender(sender)
                }
                CameraCall::CommitRemote { sender, ticket }
                | CameraCall::AbortOpen { sender, ticket } => {
                    valid_camera_sender(sender)
                        && ticket.id != 0
                        && ticket.grant != 0
                        && ticket.revision != 0
                        && ticket.backend_epoch != 0
                }
            }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraReply {
    Allowed { grant: u64 },
    Cancelled,
    Open { ticket: CameraOpenTicket },
    RemoteReady,
    Refused { reason: CameraError },
}
pub fn valid_camera_text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CAMERA_TEXT_BYTES
        && !value.chars().any(char::is_control)
}
pub fn valid_camera_id(value: &str) -> bool {
    valid_camera_text(value)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}
pub fn valid_camera_sender(value: &str) -> bool {
    value.len() <= MAX_CAMERA_TEXT_BYTES
        && value.starts_with(':')
        && value[1..].split('.').count() >= 2
        && value[1..].split('.').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}
pub fn camera_request_path(sender: &str, token: &str) -> Option<String> {
    (valid_camera_sender(sender)
        && !token.is_empty()
        && token.len() <= MAX_CAMERA_TEXT_BYTES
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then(|| {
        format!(
            "/org/freedesktop/portal/desktop/request/{}/{}",
            sender[1..]
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                })
                .collect::<String>(),
            token
        )
    })
}
pub fn valid_camera_handle(sender: &str, path: &str) -> bool {
    path.rsplit('/')
        .next()
        .and_then(|token| camera_request_path(sender, token))
        .is_some_and(|expected| expected == path)
}
pub fn encode_camera<T: Serialize>(value: &T) -> Result<Vec<u8>, CameraError> {
    let bytes = serde_json::to_vec(value).map_err(|_| CameraError::InvalidArgument)?;
    if bytes.len() > MAX_CAMERA_MESSAGE_BYTES {
        return Err(CameraError::LimitReached);
    }
    Ok(bytes)
}
pub fn decode_camera<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, CameraError> {
    if bytes.len() > MAX_CAMERA_MESSAGE_BYTES {
        return Err(CameraError::LimitReached);
    }
    serde_json::from_slice(bytes).map_err(|_| CameraError::InvalidArgument)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_handles_are_exact_and_options_cannot_claim_identity() {
        assert!(valid_camera_handle(
            ":1.2",
            "/org/freedesktop/portal/desktop/request/1_2/one"
        ));
        assert!(!valid_camera_handle(
            ":1.3",
            "/org/freedesktop/portal/desktop/request/1_2/one"
        ));
        assert!(camera_request_path(":1.2", "bad/token").is_none());
        assert!(decode_camera::<CameraRequest>(br#"{"service":"camera","version":1,"call":{"operation":"authorize_open","sender":":1.2","app_id":"settings"}}"#).is_err());
    }
    #[test]
    fn camera_maximum_snapshot_is_listable_and_invalid_replies_are_refused() {
        let mut prefs = CameraPreferences::default();
        for i in 0..MAX_CAMERA_PREFERENCES {
            let mut trial = prefs.clone();
            trial.entries.push(CameraPermissionEntry {
                principal: format!("registered:{i}{}", "x".repeat(230)),
                label: "x".repeat(256),
                permission: CameraPermission::Allow,
            });
            if trial.validate() {
                prefs = trial
            } else {
                break;
            }
        }
        assert!(!prefs.entries.is_empty());
        let mut snapshot = CameraSnapshot {
            persistence: Default::default(),
            revision: 1,
            backend: CameraBackendStatus::Ready,
            present: true,
            entries: prefs.entries,
            grants: (1..=MAX_CAMERA_GRANTS)
                .map(|i| CameraGrantView {
                    caller: Some(CameraCallerIdentity {
                        pid: u32::MAX,
                        start_ticks: u64::MAX,
                    }),
                    id: i as u64,
                    principal: Some("p".repeat(256)),
                    label: "l".repeat(256),
                    remote_count: 0,
                })
                .collect(),
        };
        assert!(snapshot.validate());
        assert!(encode_camera(&CameraSettingsReply {
            version: 1,
            result: CameraSettingsResult::Snapshot {
                snapshot: snapshot.clone()
            }
        })
        .is_ok());
        snapshot.grants[0].caller.as_mut().unwrap().pid = 0;
        assert!(!snapshot.validate());
        snapshot.grants[0].caller.as_mut().unwrap().pid = u32::MAX;
        snapshot.grants[1].id = 1;
        assert!(!snapshot.validate());
        snapshot.grants[1].id = 2;
        snapshot.present = false;
        assert!(!snapshot.validate());
        snapshot.present = true;
        snapshot.grants[0].remote_count = 5;
        assert!(!snapshot.validate());
    }
    #[test]
    fn camera_pending_reply_validates_its_snapshot() {
        let mut reply = CameraSettingsReply {
            version: CAMERA_WIRE_VERSION,
            result: CameraSettingsResult::Pending {
                snapshot: CameraSnapshot {
                    persistence: Default::default(),
                    revision: 1,
                    backend: CameraBackendStatus::NoCamera,
                    present: false,
                    entries: vec![],
                    grants: vec![],
                },
            },
        };
        assert!(reply.validate());
        if let CameraSettingsResult::Pending { snapshot } = &mut reply.result {
            snapshot.present = true
        }
        assert!(!reply.validate());
    }
    #[test]
    fn camera_preferences_and_settings_are_bounded_and_versioned() {
        let mut p = CameraPreferences::default();
        assert!(p.validate());
        p.entries.push(CameraPermissionEntry {
            principal: "registered:sample".into(),
            label: "Sample".into(),
            permission: CameraPermission::Allow,
        });
        assert!(p.validate());
        p.entries.push(p.entries[0].clone());
        assert!(!p.validate());
        let mut call = CameraSettingsRequest::new(CameraSettingsCommand::Stop { grant: 1 });
        assert!(call.validate());
        call.version += 1;
        assert!(!call.validate());
    }
}

impl CameraSnapshot {
    pub fn validate(&self) -> bool {
        self.revision != 0
            && match &self.persistence {
                CameraPersistenceStatus::Failed { principal, .. } => valid_camera_id(principal),
                _ => true,
            }
            && self.present == (self.backend == CameraBackendStatus::Ready)
            && CameraPreferences {
                entries: self.entries.clone(),
            }
            .validate()
            && self.grants.len() <= MAX_CAMERA_GRANTS
            && self.grants.iter().enumerate().all(|(index, grant)| {
                grant
                    .caller
                    .as_ref()
                    .is_none_or(CameraCallerIdentity::validate)
                    && grant.id != 0
                    && !self.grants[..index]
                        .iter()
                        .any(|other| other.id == grant.id)
                    && valid_camera_text(&grant.label)
                    && grant
                        .principal
                        .as_ref()
                        .is_none_or(|id| valid_camera_id(id))
                    && grant.remote_count as usize <= MAX_CAMERA_OWNER_REMOTES
            })
            && self
                .grants
                .iter()
                .map(|g| g.remote_count as usize)
                .sum::<usize>()
                <= MAX_CAMERA_REMOTES
            && serde_json::to_vec(self)
                .is_ok_and(|bytes| bytes.len() + 128 <= MAX_CAMERA_MESSAGE_BYTES)
    }
}
impl CameraSettingsReply {
    pub fn validate(&self) -> bool {
        self.version == CAMERA_WIRE_VERSION
            && match &self.result {
                CameraSettingsResult::Pending { snapshot }
                | CameraSettingsResult::Snapshot { snapshot }
                | CameraSettingsResult::Changed { snapshot } => snapshot.validate(),
                CameraSettingsResult::Refused { .. } => true,
            }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "purpose", rename_all = "snake_case", deny_unknown_fields)]
pub enum CameraConsentPurpose {
    #[default]
    Access,
    SettingsChange {
        principal: String,
        label: String,
        permission: CameraPermission,
    },
}
