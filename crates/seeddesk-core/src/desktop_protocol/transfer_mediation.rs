//! Recipient-bound mediation of small opaque clipboard and drag payloads.
//! Resource handles stay in the broker; helper protocols stay in the generation.
use super::*;
use crate::process_facts::{ExecutableIdentity, ProcessReference};
use anyhow::ensure;

pub const MAX_TRANSFER_MEDIATION_RULES: usize = 8;
pub const MAX_TRANSFER_MEDIATIONS: usize = 16;
pub const MAX_TRANSFER_MEDIATION_BYTES: usize = 64 * 1024;

/// Zeroized on drop (including rejected partial decodes); Debug redacts payload.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct TransferBytes(Vec<u8>);

impl TransferBytes {
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        let bytes = Self(bytes);
        ensure!(
            bytes.len() <= MAX_TRANSFER_MEDIATION_BYTES,
            "transfer payload exceeds its bound"
        );
        Ok(bytes)
    }
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl std::fmt::Debug for TransferBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TransferBytes(<hidden>)")
    }
}
impl Drop for TransferBytes {
    fn drop(&mut self) {
        seeddesk_private_text::zero_bytes(&mut self.0);
    }
}
impl<'de> Deserialize<'de> for TransferBytes {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = TransferBytes;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a bounded opaque transfer payload")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                // Preallocate the whole bound so growth never leaves a former
                // allocation containing a prefix of transferable authority.
                let mut bytes = TransferBytes(Vec::with_capacity(MAX_TRANSFER_MEDIATION_BYTES));
                while let Some(byte) = sequence.next_element::<u8>()? {
                    if bytes.len() == MAX_TRANSFER_MEDIATION_BYTES {
                        return Err(serde::de::Error::custom(
                            "transfer payload exceeds its bound",
                        ));
                    }
                    bytes.0.push(byte);
                }
                Ok(bytes)
            }
        }
        deserializer.deserialize_seq(Visitor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferMediationRule {
    pub mime_type: String,
    pub input_max_bytes: usize,
    pub output_max_bytes: usize,
}

pub fn validate_transfer_mediation_rules(rules: &[TransferMediationRule]) -> Result<()> {
    ensure!(
        rules.len() <= MAX_TRANSFER_MEDIATION_RULES,
        "too many transfer mediation rules"
    );
    let mut seen = BTreeSet::new();
    for rule in rules {
        ensure!(
            !rule.mime_type.is_empty()
                && rule.mime_type.len() <= MAX_CLIPBOARD_MIME_TYPE_LENGTH
                && !rule.mime_type.chars().any(char::is_control)
                && seen.insert(&rule.mime_type),
            "invalid or repeated transfer mediation media type"
        );
        ensure!(
            (1..=MAX_TRANSFER_MEDIATION_BYTES).contains(&rule.input_max_bytes)
                && (1..=MAX_TRANSFER_MEDIATION_BYTES).contains(&rule.output_max_bytes),
            "invalid transfer mediation byte budget"
        );
    }
    Ok(())
}

/// Broker must pin registration/process while in use; generation re-verifies peer before helper
/// calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferBusBinding {
    pub socket: Vec<u8>,
    pub socket_device: u64,
    pub socket_inode: u64,
    pub daemon: ProcessReference,
    pub executable: ExecutableIdentity,
    pub uid: u32,
    pub guid: String,
}

impl TransferBusBinding {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.socket.is_empty()
                && self.socket.len() <= 107
                && self.socket[0] == b'/'
                && !self.socket.contains(&0),
            "invalid registered transfer bus endpoint"
        );
        ensure!(
            self.socket_device != 0
                && self.socket_inode != 0
                && self.daemon.pid != 0
                && self.daemon.start_ticks != 0
                && self.executable.device != 0
                && self.executable.inode != 0
                && !self.executable.path.is_empty()
                && self.executable.path.len() <= 4096
                && !self.executable.path.chars().any(char::is_control)
                && Path::new(&self.executable.path).is_absolute(),
            "invalid registered transfer bus identity"
        );
        ensure!(
            !self.guid.is_empty()
                && self.guid.len() <= 128
                && !self.guid.chars().any(char::is_control),
            "invalid registered transfer bus incarnation"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferEndpoint {
    pub application_id: String,
    pub application_instance: DesktopApplicationInstance,
    pub bus: TransferBusBinding,
}
impl TransferEndpoint {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.application_id.is_empty()
                && self.application_id.len() <= 256
                && !self.application_id.chars().any(char::is_control),
            "invalid transfer application label"
        );
        ensure!(
            match self.application_instance {
                DesktopApplicationInstance::Launch { serial } => serial != 0,
                DesktopApplicationInstance::Process { pid, start_ticks } =>
                    pid != 0 && start_ticks != 0,
            },
            "invalid transfer application instance"
        );
        self.bus.validate()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferMediationRequest {
    pub request: u64,
    pub rule: TransferMediationRule,
    pub source: TransferEndpoint,
    pub recipient: TransferEndpoint,
    pub bytes: TransferBytes,
}
impl TransferMediationRequest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.request != 0,
            "transfer mediation has no request identity"
        );
        validate_transfer_mediation_rules(std::slice::from_ref(&self.rule))?;
        self.source.validate()?;
        self.recipient.validate()?;
        ensure!(
            self.bytes.len() <= self.rule.input_max_bytes,
            "transfer mediation input exceeds its declaration"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferMediationResult {
    Prepared { bytes: TransferBytes },
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferMediationDelivery {
    Delivered { bytes_written: usize },
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMediationEnd {
    Refused,
    SourceGone,
    RecipientGone,
    OfferChanged,
    DeliveryFailed,
    HelperClosed,
    SessionInactive,
    GenerationReplaced,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_bytes_are_bounded_and_debug_is_redacted() {
        let bytes = TransferBytes::new(b"transferable-token".to_vec()).unwrap();
        assert_eq!(bytes.as_slice(), b"transferable-token");
        assert_eq!(format!("{bytes:?}"), "TransferBytes(<hidden>)");
        assert!(TransferBytes::new(vec![0; MAX_TRANSFER_MEDIATION_BYTES + 1]).is_err());
        let encoded = serde_json::to_vec(&bytes).unwrap();
        let decoded: TransferBytes = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(bytes, decoded);
        assert!(serde_json::from_str::<TransferBytes>("[1,2,300]").is_err());
        let excessive = format!(
            "[{}]",
            vec!["0"; MAX_TRANSFER_MEDIATION_BYTES + 1].join(",")
        );
        assert!(serde_json::from_str::<TransferBytes>(&excessive).is_err());
    }

    #[test]
    fn transfer_rules_reject_ambiguous_or_unbounded_declarations() {
        let rule = TransferMediationRule {
            mime_type: "application/test".into(),
            input_max_bytes: 4096,
            output_max_bytes: 4096,
        };
        assert!(validate_transfer_mediation_rules(std::slice::from_ref(&rule)).is_ok());
        assert!(validate_transfer_mediation_rules(&[rule.clone(), rule.clone()]).is_err());
        assert!(validate_transfer_mediation_rules(&[TransferMediationRule {
            input_max_bytes: 0,
            ..rule.clone()
        }])
        .is_err());
        assert!(validate_transfer_mediation_rules(&[TransferMediationRule {
            output_max_bytes: MAX_TRANSFER_MEDIATION_BYTES + 1,
            ..rule
        }])
        .is_err());
        assert!(validate_transfer_mediation_rules(&[]).is_ok());
    }
}
