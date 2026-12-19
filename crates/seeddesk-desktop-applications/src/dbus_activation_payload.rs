//! Service identity and one-use activation proof come from the approved launch, never this payload.
//! Payload mode delivers only on that launch's fresh private bus; live-app routing is a separate
//! generation decision.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    dbus::{owned_value::OwnedValue, Value},
    desktop_protocol::{ApplicationValue, MAX_LAUNCH_PARAMETER_BYTES},
};
use serde::{Deserialize, Serialize};

pub const MAX_PAYLOAD_BYTES: usize = 32 * 1024;
pub const MAX_ACTION_BYTES: usize = 128;
pub const MAX_PAYLOAD_ARGUMENTS: usize = 8;
/// Maximum for one URI that needs no JSON escaping. `encode` remains the
/// authority for the complete envelope, including multiple or escaped URIs.
pub const MAX_SINGLE_OPEN_URI_BYTES: usize =
    MAX_PAYLOAD_BYTES - br#"{"call":{"kind":"open","uris":[""]}}"#.len();
const LAUNCH_PARAMETER: &str = "dbus-activation-payload";

pub fn valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.contains('.')
        && name.split('.').all(|element| {
            let mut bytes = element.bytes();
            bytes.next().is_some_and(|first| {
                !first.is_ascii_digit()
                    && (first.is_ascii_alphabetic() || matches!(first, b'_' | b'-'))
            }) && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationPayload {
    pub call: ActivationCall,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActivationCall {
    Activate {},
    Open {
        uris: Vec<String>,
    },
    ActivateAction {
        action: String,
        target: Option<OwnedValue>,
    },
}

impl ActivationPayload {
    pub fn validate(&self) -> Result<()> {
        if let ActivationCall::Open { uris } = &self.call {
            // This transport never interprets, decodes or normalizes a URI.
            // Compose fields and attachment capability remain feature policy.
            let mut bytes = 0usize;
            if uris.is_empty() {
                bail!("the application URI list is empty");
            }
            for uri in uris {
                let scheme = uri.split_once(':').map(|(scheme, _)| scheme);
                if !scheme.is_some_and(|scheme| {
                    scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
                        && scheme.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.')
                        })
                }) || uri
                    .bytes()
                    .any(|byte| byte.is_ascii_control() || byte == b' ')
                {
                    bail!("an application URI is invalid");
                }
                bytes = bytes
                    .checked_add(uri.len())
                    .filter(|bytes| *bytes <= MAX_SINGLE_OPEN_URI_BYTES)
                    .context("the application URI list is too large")?;
            }
        }
        if let ActivationCall::ActivateAction { action, target } = &self.call {
            // GAction names: retain dots, including any prefix. Feature policy
            // chooses which action to call before this generic transport.
            if action.is_empty()
                || action.len() > MAX_ACTION_BYTES
                || !action
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
            {
                bail!("the application action name is invalid");
            }
            if let Some(target) = target {
                target
                    .validate()
                    .map_err(|_| anyhow::anyhow!("the application action target is invalid"))?;
            }
        }
        Ok(())
    }

    /// `Activate` takes platform data alone. `Open` takes unchanged URI strings
    /// as `as`. An action takes an `av` with exactly zero or one variant.
    #[allow(dead_code)] // Receiving-side API, used by the holder binary.
    pub fn application_call(&self, platform_data: Value) -> Result<(&'static str, Vec<Value>)> {
        self.validate()?;
        Ok(match &self.call {
            ActivationCall::Activate {} => ("Activate", vec![platform_data]),
            ActivationCall::Open { uris } => (
                "Open",
                vec![
                    Value::Array {
                        element: "s".to_owned(),
                        items: uris.iter().cloned().map(Value::Str).collect(),
                    },
                    platform_data,
                ],
            ),
            ActivationCall::ActivateAction { action, target } => (
                "ActivateAction",
                vec![
                    Value::Str(action.clone()),
                    Value::Array {
                        element: "v".to_owned(),
                        items: target
                            .as_ref()
                            .map(|value| {
                                value
                                    .to_value()
                                    .map(|value| Value::Variant(Box::new(value)))
                                    .map_err(|_| {
                                        anyhow::anyhow!("the application action target is invalid")
                                    })
                            })
                            .transpose()?
                            .into_iter()
                            .collect(),
                    },
                    platform_data,
                ],
            ),
        })
    }
}

/// Encodes JSON with a separate envelope budget. The codec additionally bounds
/// the target's wire and JSON representations to 16 KiB, depth 8 and 256 nodes.
pub fn encode(payload: &ActivationPayload) -> Result<Vec<u8>> {
    payload.validate()?;
    let bytes = serde_json::to_vec(payload)
        .map_err(|_| anyhow::anyhow!("the application activation payload could not be encoded"))?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        bail!("the application activation payload is too large");
    }
    Ok(bytes)
}

#[allow(dead_code)] // Receiving-side API, used by the holder binary.
pub fn decode(bytes: &[u8]) -> Result<ActivationPayload> {
    if bytes.is_empty() || bytes.len() > MAX_PAYLOAD_BYTES {
        bail!("the application activation payload is empty or too large");
    }
    // Do not include decoder errors: they can contain retained target content.
    let payload: ActivationPayload = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("the application activation payload is malformed"))?;
    payload.validate()?;
    Ok(payload)
}

pub fn launch_argument() -> ApplicationValue {
    ApplicationValue::LaunchParameter {
        name: parameter_name(0),
        prefix: argument_prefix(0),
        suffix: String::new(),
    }
}

fn payload_argument(index: usize) -> ApplicationValue {
    ApplicationValue::OptionalLaunchParameter {
        name: parameter_name(index),
        prefix: argument_prefix(index),
        suffix: String::new(),
    }
}

/// Launch protocol caps each parameter at 4096 bytes, so 8 slots carry the envelope.
pub fn launch_arguments() -> Vec<ApplicationValue> {
    std::iter::once(launch_argument())
        .chain((1..MAX_PAYLOAD_ARGUMENTS).map(payload_argument))
        .collect()
}

pub fn launch_parameters(payload: &ActivationPayload) -> Result<BTreeMap<String, Vec<u8>>> {
    let bytes = encode(payload)?;
    launch_parameters_bytes(&bytes)
}

/// Shared bounded byte transport; each consumer validates its own typed body.
pub fn launch_parameters_bytes(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    if bytes.is_empty() || bytes.len() > MAX_PAYLOAD_BYTES || bytes.contains(&0) {
        bail!("the application payload is empty, too large or invalid");
    }
    Ok(bytes
        .chunks(MAX_LAUNCH_PARAMETER_BYTES)
        .enumerate()
        .map(|(index, chunk)| (parameter_name(index), chunk.to_vec()))
        .collect())
}

pub fn parameter_name(index: usize) -> String {
    if index == 0 {
        LAUNCH_PARAMETER.to_owned()
    } else {
        format!("{LAUNCH_PARAMETER}-{index}")
    }
}

fn argument_prefix(index: usize) -> String {
    format!("--activation-payload-{index}=")
}

/// Reassembles consecutively numbered arguments before interpreting JSON.
/// Prefixes make omitted, repeated or reordered optional slots a refusal.
/// Chunks can split UTF-8 sequences: launch parameters and argv retain bytes.
#[allow(dead_code)] // Receiving-side API, used by the holder binary.
pub fn decode_arguments(arguments: &[impl AsRef<[u8]>]) -> Result<ActivationPayload> {
    decode(&decode_argument_bytes(arguments)?)
}

#[allow(dead_code)] // Shared with the native argv receiving mode.
pub fn decode_argument_bytes(arguments: &[impl AsRef<[u8]>]) -> Result<Vec<u8>> {
    if arguments.is_empty() || arguments.len() > MAX_PAYLOAD_ARGUMENTS {
        bail!("the application activation payload has an invalid argument count");
    }
    let mut bytes = Vec::new();
    for (index, argument) in arguments.iter().enumerate() {
        let prefix = argument_prefix(index);
        let chunk = argument
            .as_ref()
            .strip_prefix(prefix.as_bytes())
            .context("the application activation payload arguments are out of order")?;
        if chunk.is_empty() || chunk.len() > MAX_LAUNCH_PARAMETER_BYTES || chunk.contains(&0) {
            bail!("an application activation payload argument is invalid");
        }
        let total = bytes
            .len()
            .checked_add(chunk.len())
            .context("the application activation payload is too large")?;
        if total > MAX_PAYLOAD_BYTES {
            bail!("the application activation payload is too large");
        }
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}
