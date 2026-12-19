//! Private helper/generation protocol. Opaque data is never printed. This
//! transport carries no descriptors or caller authority; ingress reconstructs
//! identity from the authenticated relay and original bus/caller proof.
use super::{
    custody::{Binding, Receipt},
    messages::Notice,
    Fields,
};
use crate::file_view::Manifest;
use anyhow::{ensure, Result};
use seeddesk_core::service_principal::DelegatedProcessIdentity;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

pub const SERVICE: &str = "email_compose";
const VERSION: u32 = 1;
const MAX_BYTES: usize = seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES;
pub type Id = [u8; 16];

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub bus: DelegatedProcessIdentity,
    pub sender: String,
    pub handle: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Begin {
        fields: Fields,
        attachments: usize,
        parent: String,
        activation_token: Option<String>,
        association_hint: Option<String>,
    },
    Choose {
        id: Id,
    },
    Prepare {
        id: Id,
        staged: Option<Manifest>,
    },
    Publish {
        id: Id,
        custody: Option<Receipt>,
    },
    Receipt {
        id: Id,
    },
    WaitReceipt {
        id: Id,
    },
    SaveDefault {
        id: Id,
    },
    Abandon,
    Complete {
        id: Id,
        saved: bool,
        warning: Option<Notice>,
    },
    Cancel {
        id: Id,
    },
    Finished {
        id: Id,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    service: String,
    version: u32,
    pub scope: Scope,
    pub operation: Operation,
}
impl Call {
    pub fn new(scope: Scope, operation: Operation) -> Self {
        Self {
            service: SERVICE.into(),
            version: VERSION,
            scope,
            operation,
        }
    }
    pub fn decode(bytes: &[u8], descriptor: bool) -> Result<Self> {
        let call: Self = decode(bytes, descriptor)?;
        ensure!(
            call.service == SERVICE && call.version == VERSION,
            "unsupported composition service"
        );
        Ok(call)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Acknowledged,
    RefusedBeforeDispatch,
    Unconfirmed,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Begun {
        id: Id,
        principal: Option<seeddesk_core::service_principal::DesktopServicePrincipal>,
    },
    Prepared {
        binding: Binding,
    },
    Dispatched,
    Status {
        cancelled: bool,
        outcome: Option<Outcome>,
    },
    SaveAllowed,
    Completed,
    Unavailable {
        notice: Notice,
    },
}

pub fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    struct Bounded(Vec<u8>);
    impl io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_BYTES - self.0.len() {
                return Err(io::Error::other("composition transport limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut out = Bounded(Vec::new());
    serde_json::to_writer(&mut out, value)
        .map_err(|_| anyhow::anyhow!("invalid composition transport"))?;
    Ok(out.0)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8], descriptor: bool) -> Result<T> {
    ensure!(
        !descriptor && !bytes.is_empty() && bytes.len() <= MAX_BYTES,
        "invalid composition transport"
    );
    serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid composition transport"))
}
