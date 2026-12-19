//! Read/launch selector for the normal owned menu-entry activation route.
//! A selector is public addressing metadata, never authority to create/remove
//! entries or bypass consent. All execution decisions belong to the generation.

use super::{authority::AuthenticatedCaller, publication, store::InstallationId};
use anyhow::{ensure, Context, Result};
use seeddesk_core::desktop_protocol::{validate_launch_activation_source, LaunchActivationSource};
use serde::{Deserialize, Serialize};
use std::{ffi::OsString, path::Path, time::Duration};

pub const ARGUMENT: &str = "--seeddesk-owned-launch";
pub const SERVICE: &str = "owned_launcher";
pub const EXPORT_RECIPE: &str = "launches/owned-launcher";
const MAX_SELECTOR_BYTES: usize = 1024;
const MAX_REQUEST_BYTES: usize = 2048;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    owner: String,
    installation: String,
    namespace: String,
    desktop_file_id: String,
}
impl std::fmt::Debug for Selector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Selector(<redacted>)")
    }
}
impl Selector {
    pub fn for_caller(caller: &AuthenticatedCaller, desktop_file_id: &str) -> Result<Self> {
        let selector = Self {
            owner: publication::stable_owner_key(&caller.runtime.owner)?,
            installation: caller.source.installation_key.clone(),
            namespace: caller.runtime.owner.namespace.clone(),
            desktop_file_id: desktop_file_id.to_owned(),
        };
        selector.validate()?;
        Ok(selector)
    }
    fn validate(&self) -> Result<()> {
        let key = |value: &str| {
            !value.is_empty()
                && value.len() <= 256
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
        };
        ensure!(
            self.owner.len() == 64
                && self
                    .owner
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid launcher selector"
        );
        ensure!(
            key(&self.installation) && key(&self.namespace),
            "invalid launcher selector"
        );
        let suffix = self
            .desktop_file_id
            .strip_prefix(&self.namespace)
            .and_then(|s| s.strip_prefix('.'))
            .and_then(|s| s.strip_suffix(".desktop"));
        ensure!(
            self.desktop_file_id.len() <= 255
                && suffix.is_some_and(|s| !s.is_empty())
                && self
                    .desktop_file_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && self
                    .desktop_file_id
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric),
            "invalid launcher selector"
        );
        Ok(())
    }
    pub fn as_id(&self) -> InstallationId<'_> {
        InstallationId {
            owner: &self.owner,
            installation_key: &self.installation,
            app_id: &self.namespace,
            desktop_file_id: &self.desktop_file_id,
        }
    }
    #[cfg(test)]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }
    pub fn desktop_file_id(&self) -> &str {
        &self.desktop_file_id
    }
    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        let encoded = serde_json::to_string(self)?;
        ensure!(
            encoded.len() <= MAX_SELECTOR_BYTES,
            "launcher selector too large"
        );
        Ok(encoded)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_SELECTOR_BYTES,
            "launcher selector too large"
        );
        let decoded: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid launcher selector"))?;
        decoded.validate()?;
        Ok(decoded)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    service: String,
    version: u32,
    pub selector: Selector,
    pub activation_token: Option<String>,
}
impl Request {
    pub fn new(selector: Selector, activation_token: Option<String>) -> Result<Self> {
        let request = Self {
            service: SERVICE.into(),
            version: 1,
            selector,
            activation_token,
        };
        request.validate()?;
        Ok(request)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.service == SERVICE && self.version == 1,
            "unsupported owned launch request"
        );
        self.selector.validate()?;
        let source = match &self.activation_token {
            Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 1,
                token: token.clone(),
            },
            None => LaunchActivationSource::DesktopServiceRequest { request: 1 },
        };
        validate_launch_activation_source(&source)?;
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let encoded = serde_json::to_vec(self)?;
        ensure!(
            encoded.len() <= MAX_REQUEST_BYTES,
            "owned launch request too large"
        );
        Ok(encoded)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_REQUEST_BYTES,
            "owned launch request too large"
        );
        let request: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid owned launch request"))?;
        request.validate()?;
        Ok(request)
    }
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Launched,
    Unavailable,
}

pub fn command(launcher: &Path, publication: &Path, selector: &Selector) -> Result<Vec<String>> {
    ensure!(
        launcher.is_absolute() && publication.is_absolute(),
        "owned launcher paths must be absolute"
    );
    Ok(vec![
        launcher
            .to_str()
            .context("invalid account launcher path")?
            .into(),
        seeddesk_core::activation_exports::EXEC_ARGUMENT.into(),
        publication
            .to_str()
            .context("invalid runtime export path")?
            .into(),
        EXPORT_RECIPE.into(),
        selector.encode()?,
    ])
}

pub fn run(arguments: &[OsString]) -> Result<()> {
    let [selector] = arguments else {
        anyhow::bail!("owned launch needs exactly one selector");
    };
    let selector = Selector::decode(selector.as_encoded_bytes())?;
    // Single-threaded frontend with no children, so env::remove_var is sound before forwarding the
    // token.
    let token = std::env::var_os("XDG_ACTIVATION_TOKEN");
    std::env::remove_var("XDG_ACTIVATION_TOKEN");
    std::env::remove_var("DESKTOP_STARTUP_ID");
    let token = token
        .map(|value| {
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid activation token"))
        })
        .transpose()?;
    let request = Request::new(selector, token)?.encode()?;
    let uid = unsafe { libc::getuid() };
    let answer = seeddesk_core::desktop_service::call(
        &seeddesk_core::desktop_service::socket_path(uid),
        &request,
        None,
        None,
        Duration::from_secs(30),
    )?;
    ensure!(answer.len() <= 128, "invalid owned launch answer");
    ensure!(
        matches!(
            serde_json::from_slice::<Reply>(&answer)
                .map_err(|_| anyhow::anyhow!("invalid owned launch answer"))?,
            Reply::Launched
        ),
        "the launcher is unavailable"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
