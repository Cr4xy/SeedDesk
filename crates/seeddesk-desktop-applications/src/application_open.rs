//! Identity metadata for a structured Open on a fresh private bus. The opaque
//! URI payload stays separate. This describes a file view, not a permission,
//! application identity proof, consumer acknowledgement or attachment lease.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub const ARGUMENT: &str = "--seeddesk-dbus-open-payload";
pub const PARAMETER: &str = "open-identity";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    version: u32,
    service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_view: Option<crate::file_view::Reference>,
}
impl Identity {
    pub fn new(service: &str, file_view: Option<&crate::file_view::Reference>) -> Result<Self> {
        let identity = Self {
            version: 1,
            service: service.into(),
            file_view: file_view.cloned(),
        };
        identity.validate()?;
        Ok(identity)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1 && crate::dbus_activation_payload::valid_service_name(&self.service),
            "invalid application Open identity"
        );
        if let Some(view) = &self.file_view {
            view.validate()?;
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)
            .map_err(|_| anyhow::anyhow!("invalid application Open identity"))?;
        ensure!(
            bytes.len() <= seeddesk_core::desktop_protocol::MAX_LAUNCH_PARAMETER_BYTES,
            "application Open identity exceeds its launch slot"
        );
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty()
                && bytes.len() <= seeddesk_core::desktop_protocol::MAX_LAUNCH_PARAMETER_BYTES,
            "invalid application Open identity size"
        );
        let identity: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid application Open identity"))?;
        identity.validate()?;
        Ok(identity)
    }

    pub fn service(&self) -> &str {
        &self.service
    }
    pub fn file_view(&self) -> Option<&crate::file_view::Reference> {
        self.file_view.as_ref()
    }
}
