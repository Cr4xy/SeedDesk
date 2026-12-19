//! Bounded, content-free identity for one SeedDesk application crash.
//!
//! The privileged broker records this summary before it gathers any raw
//! evidence. The desktop generation may hand the same small value to the
//! Mutator's dormant-chat helper, while raw journal and coredump text stays in
//! a root-owned capsule and crosses into an agent only through the existing
//! diagnostic-consent portal.

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

pub const APPLICATION_CRASH_DIRECTORY: &str = crate::locations::APPLICATION_CRASH_DIRECTORY;
pub const APPLICATION_CRASH_SCHEMA: u32 = 1;
pub const APPLICATION_CRASH_SUMMARY_FILE: &str = "summary.json";
pub const APPLICATION_CRASH_EVIDENCE_FILE: &str = "evidence.txt";
pub const MAX_APPLICATION_CRASH_CAPSULES: usize = 32;
pub const MAX_APPLICATION_CRASH_SUMMARY_BYTES: usize = 16 * 1024;
pub const MAX_APPLICATION_CRASH_EVIDENCE_BYTES: usize = 256 * 1024;
pub const MAX_APPLICATION_CRASH_HELPER_BYTES: usize = 4096;
pub const MUTATOR_APPLICATION_CRASH_ARGUMENT_PREFIX: &str = "--seeddesk-mutator-prepare-app-crash=";
const MAX_RUN_ID_BYTES: usize = 128;

/// How the broker-observed process ended. This deliberately carries no error
/// text: the generation needs only the class, while raw details remain in the
/// consent-gated capsule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplicationExitOutcome {
    Success {},
    ExitCode { code: i32 },
    Signal { signal: i32 },
    WaitFailed {},
}

impl ApplicationExitOutcome {
    /// Excludes HUP/INT/TERM (normal stop requests); keeps KILL (may be OOM) and fault signals.
    #[must_use]
    pub const fn needs_investigation(self) -> bool {
        match self {
            Self::Success {}
            | Self::Signal { signal: 1 }
            | Self::Signal { signal: 2 }
            | Self::Signal { signal: 15 } => false,
            Self::ExitCode { .. } | Self::Signal { .. } | Self::WaitFailed {} => true,
        }
    }

    #[must_use]
    pub fn plain_description(self) -> String {
        match self {
            Self::Success {} => "ended normally".to_owned(),
            Self::ExitCode { code } => format!("exited with status {code}"),
            Self::Signal { signal } => format!("was stopped by signal {signal}"),
            Self::WaitFailed {} => "ended, but its final status could not be read".to_owned(),
        }
    }

    fn validate(self) -> Result<()> {
        match self {
            Self::Success {} | Self::WaitFailed {} => Ok(()),
            Self::ExitCode { code } if (1..=255).contains(&code) => Ok(()),
            Self::Signal { signal } if (1..=64).contains(&signal) => Ok(()),
            Self::ExitCode { .. } => bail!("application exit status is outside its closed range"),
            Self::Signal { .. } => bail!("application exit signal is outside its closed range"),
        }
    }
}

/// Which registered half of an application the broker was supervising.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationProcessRole {
    Window,
    Background,
}

impl ApplicationProcessRole {
    #[must_use]
    pub const fn plain_label(self) -> &'static str {
        match self {
            Self::Window => "window process",
            Self::Background => "background process",
        }
    }
}

/// Safe metadata written beside one frozen evidence file and passed to the
/// helper which prepares its dormant investigation chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationCrashReport {
    pub schema: u32,
    pub incident_id: String,
    pub application_id: String,
    pub build_id: String,
    pub process_role: ApplicationProcessRole,
    pub outcome: ApplicationExitOutcome,
    pub occurred_unix_ms: u64,
    pub lifetime_millis: u64,
    pub run_id: String,
    pub broker_build_id: String,
    pub pid: u32,
    pub start_ticks: Option<u64>,
    pub executable_device: u64,
    pub executable_inode: u64,
}

/// The deliberately smaller part a desktop needs in order to ask Mutator for
/// an investigation. Process and executable provenance remains inside the
/// capsule and is revealed only with diagnostic consent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationCrashChatRequest {
    pub incident_id: String,
    pub application_id: String,
    pub build_id: String,
    pub process_role: ApplicationProcessRole,
    pub outcome: ApplicationExitOutcome,
    pub occurred_unix_ms: u64,
    pub lifetime_millis: u64,
}

impl ApplicationCrashChatRequest {
    pub fn validate(&self) -> Result<()> {
        validate_incident_id(&self.incident_id)?;
        validate_safe_identity(&self.application_id, 64, "application identity")?;
        validate_safe_identity(&self.build_id, 128, "application build identity")?;
        self.outcome.validate()?;
        ensure!(
            self.outcome.needs_investigation(),
            "an application crash chat request describes an intentional stop"
        );
        ensure!(self.occurred_unix_ms > 0, "application crash time is zero");
        let encoded = serde_json::to_vec(self)?;
        ensure!(
            encoded.len() <= MAX_APPLICATION_CRASH_HELPER_BYTES,
            "application crash helper argument exceeds its byte limit"
        );
        Ok(())
    }

    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        Ok(serde_json::to_string(self)?)
    }
}

impl From<&ApplicationCrashReport> for ApplicationCrashChatRequest {
    fn from(report: &ApplicationCrashReport) -> Self {
        Self {
            incident_id: report.incident_id.clone(),
            application_id: report.application_id.clone(),
            build_id: report.build_id.clone(),
            process_role: report.process_role,
            outcome: report.outcome,
            occurred_unix_ms: report.occurred_unix_ms,
            lifetime_millis: report.lifetime_millis,
        }
    }
}

impl ApplicationCrashReport {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == APPLICATION_CRASH_SCHEMA,
            "unsupported application-crash schema {}",
            self.schema
        );
        validate_incident_id(&self.incident_id)?;
        validate_safe_identity(&self.application_id, 64, "application identity")?;
        validate_safe_identity(&self.build_id, 128, "application build identity")?;
        validate_safe_identity(&self.broker_build_id, 128, "broker build identity")?;
        validate_safe_identity(&self.run_id, MAX_RUN_ID_BYTES, "SeedDesk run identity")?;
        self.outcome.validate()?;
        ensure!(
            self.outcome.needs_investigation(),
            "an application crash report describes an intentional stop"
        );
        ensure!(self.occurred_unix_ms > 0, "application crash time is zero");
        ensure!(self.pid > 0, "application crash process ID is zero");
        ensure!(
            self.executable_device > 0 && self.executable_inode > 0,
            "application crash executable identity is incomplete"
        );
        let encoded = serde_json::to_vec(self)?;
        ensure!(
            encoded.len() <= MAX_APPLICATION_CRASH_SUMMARY_BYTES,
            "application crash summary exceeds its byte limit"
        );
        Ok(())
    }
}

pub fn validate_incident_id(incident_id: &str) -> Result<()> {
    if incident_id.len() != 32
        || !incident_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        bail!("application crash incident is not a 32-character lowercase hexadecimal identity");
    }
    Ok(())
}

fn validate_safe_identity(value: &str, maximum: usize, label: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > maximum
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        bail!("{label} is invalid");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> ApplicationCrashReport {
        ApplicationCrashReport {
            schema: APPLICATION_CRASH_SCHEMA,
            incident_id: "0123456789abcdef0123456789abcdef".to_owned(),
            application_id: "seedterm".to_owned(),
            build_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            process_role: ApplicationProcessRole::Window,
            outcome: ApplicationExitOutcome::Signal { signal: 11 },
            occurred_unix_ms: 1_790_000_000_123,
            lifetime_millis: 412,
            run_id: "session-1".to_owned(),
            broker_build_id: "broker-build".to_owned(),
            pid: 1245,
            start_ticks: Some(9876),
            executable_device: 8,
            executable_inode: 99,
        }
    }

    #[test]
    fn only_unexpected_application_ends_need_an_investigation() {
        for outcome in [
            ApplicationExitOutcome::Success {},
            ApplicationExitOutcome::Signal { signal: 1 },
            ApplicationExitOutcome::Signal { signal: 2 },
            ApplicationExitOutcome::Signal { signal: 15 },
        ] {
            assert!(!outcome.needs_investigation(), "accepted {outcome:?}");
        }
        for outcome in [
            ApplicationExitOutcome::ExitCode { code: 1 },
            ApplicationExitOutcome::Signal { signal: 6 },
            ApplicationExitOutcome::Signal { signal: 9 },
            ApplicationExitOutcome::Signal { signal: 11 },
            ApplicationExitOutcome::WaitFailed {},
        ] {
            assert!(outcome.needs_investigation(), "ignored {outcome:?}");
        }
    }

    #[test]
    fn crash_report_and_helper_request_are_small_closed_payloads() {
        let report = report();
        report.validate().unwrap();
        let encoded = serde_json::to_string(&report).unwrap();
        assert!(encoded.len() < MAX_APPLICATION_CRASH_SUMMARY_BYTES);
        assert_eq!(
            serde_json::from_str::<ApplicationCrashReport>(&encoded).unwrap(),
            report
        );
        let helper = ApplicationCrashChatRequest::from(&report);
        assert_eq!(
            serde_json::from_str::<ApplicationCrashChatRequest>(&helper.encode().unwrap()).unwrap(),
            helper
        );
    }

    #[test]
    fn crash_report_refuses_success_and_path_like_identifiers() {
        let mut report = report();
        report.outcome = ApplicationExitOutcome::Success {};
        assert!(report.validate().is_err());
        report.outcome = ApplicationExitOutcome::WaitFailed {};
        report.incident_id = "../0123456789abcdef0123456789abc".to_owned();
        assert!(report.validate().is_err());
        report.incident_id = "0123456789abcdef0123456789abcdef".to_owned();
        report.application_id = "../../terminal".to_owned();
        assert!(report.validate().is_err());
        report.application_id = "seedterm".to_owned();
        report.outcome = ApplicationExitOutcome::Signal { signal: 65 };
        assert!(report.validate().is_err());
        report.outcome = ApplicationExitOutcome::ExitCode { code: -1 };
        assert!(report.validate().is_err());
    }
}
