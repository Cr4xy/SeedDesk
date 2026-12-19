//! Optional persistent identity facts authenticated by the desktop broker.
//!
//! A launch family and its runtime owner are separate from this fact: a
//! terminal's descendants share its launch, but do not inherit its persistent
//! permissions. Neither process descriptions nor application-supplied labels
//! establish a principal. Absence means consent remains instance-scoped.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Internal launch-sequencing fd env var (never an application identity or permission). Broker
/// passes an inherited socket for an accepted launcher at Slot::SERVICE_LAUNCH_ADMISSION and names
/// that slot number here.
pub const SERVICE_LAUNCH_ADMISSION_ENV: &str = "SEEDDESK_SERVICE_LAUNCH_ADMISSION_FD";
pub const SERVICE_LAUNCH_ADMITTED: u8 = 1;

pub const MAX_REGISTERED_PRINCIPAL_ID_BYTES: usize = 64;
pub const MAX_FLATPAK_PRINCIPAL_ID_BYTES: usize = 255;

/// Process incarnation captured by an authenticated transport. Shape validation
/// alone does not authenticate the sender or this claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegatedProcessIdentity {
    pub pid: u32,
    pub start_ticks: u64,
}

impl DelegatedProcessIdentity {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.pid != 0 && self.start_ticks != 0,
            "invalid delegated process incarnation"
        );
        Ok(())
    }
}

/// Broker-authenticated application identity for remembered policy (deserialization/validation
/// checks shape only, never authority). Only broker-authenticated request facts may supply it, and
/// granted resources must still belong to the request's runtime owner.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopServicePrincipal {
    /// The caller runs the exact retained executable of its registered launch,
    /// in that launch's execution domain. The immutable registry ID survives
    /// launches, application updates, and desktop restarts.
    Registered { application_id: String },
    /// Sandbox identity proven by an authenticated launcher and bound to the live process and
    /// execution domain; read-only .flatpak-info metadata is insufficient, and brokers without
    /// attestation emit no Flatpak principal.
    Flatpak { application_id: String },
}

impl DesktopServicePrincipal {
    pub fn application_id(&self) -> &str {
        match self {
            Self::Registered { application_id } | Self::Flatpak { application_id } => {
                application_id
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        let id = self.application_id();
        let valid = match self {
            Self::Registered { .. } => {
                !id.is_empty()
                    && id.len() <= MAX_REGISTERED_PRINCIPAL_ID_BYTES
                    && !id.bytes().all(|byte| byte == b'.')
                    && id.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'-' | b'.')
                    })
            }
            Self::Flatpak { .. } => {
                id.len() <= MAX_FLATPAK_PRINCIPAL_ID_BYTES
                    && id.split('.').count() >= 3
                    && id.split('.').all(|part| {
                        !part.is_empty()
                            && part.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
                            })
                    })
            }
        };
        ensure!(valid, "invalid persistent application principal");
        Ok(())
    }

    /// A collision-free policy-store key. This grants no authority by itself.
    pub fn permission_key(&self) -> Result<String> {
        self.validate()?;
        let kind = match self {
            Self::Registered { .. } => "registered",
            Self::Flatpak { .. } => "flatpak",
        };
        Ok(format!("{kind}:{}", self.application_id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_keys_separate_identity_domains_and_preserve_case() {
        let registered = DesktopServicePrincipal::Registered {
            application_id: "org.example.browser".into(),
        };
        let flatpak = DesktopServicePrincipal::Flatpak {
            application_id: "org.example.browser".into(),
        };
        assert_ne!(
            registered.permission_key().unwrap(),
            flatpak.permission_key().unwrap()
        );
        assert_eq!(registered.application_id(), "org.example.browser");
        let flatpak = DesktopServicePrincipal::Flatpak {
            application_id: "org.example.Browser".into(),
        };
        assert_eq!(
            flatpak.permission_key().unwrap(),
            "flatpak:org.example.Browser"
        );
        let wire = serde_json::to_vec(&flatpak).unwrap();
        assert_eq!(
            serde_json::from_slice::<DesktopServicePrincipal>(&wire).unwrap(),
            flatpak
        );
    }

    #[test]
    fn malformed_and_oversized_principals_have_no_policy_key() {
        for application_id in [
            "",
            ".",
            "..",
            "UPPERCASE",
            "a:b",
            "a/b",
            "a\n",
            &"x".repeat(65),
        ] {
            assert!(DesktopServicePrincipal::Registered {
                application_id: application_id.into(),
            }
            .permission_key()
            .is_err());
        }
        for application_id in [
            "",
            "org.example",
            "org..Browser",
            ".org.example.Browser",
            "org.example.Browser/other",
            &format!("org.example.{}", "x".repeat(255)),
        ] {
            assert!(DesktopServicePrincipal::Flatpak {
                application_id: application_id.into(),
            }
            .permission_key()
            .is_err());
        }
        assert!(serde_json::from_str::<DesktopServicePrincipal>(
            r#"{"kind":"registered","application_id":"terminal","sender":"spoof"}"#
        )
        .is_err());
    }
}
