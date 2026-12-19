//! Request from a recovery worker (the only process knowing the failed non-Original theme before
//! restoring Original) to Mutator's bounded dormant-chat helper.
//! Uses the same bounded helper as app crash reports; raw journal text stays behind Mutator's
//! diagnostic-consent portal.

use super::theme::ThemeName;
use serde::{Deserialize, Serialize};

/// The command-line prefix Mutator's helper reads the encoded request from.
pub const ARGUMENT_PREFIX: &str = "--seeddesk-mutator-prepare-appearance-crash=";
pub const MAX_ENCODED_BYTES: usize = 4096;
const MAX_BUILD_ID_BYTES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppearanceCrashRequest {
    /// The theme recovery replaced with Original.
    pub theme: String,
    /// The desktop build that failed under it; its recovery worker runs the
    /// same executable.
    pub desktop_build_id: String,
    /// When the recovery worker took over, moments after the failure.
    pub recovered_unix_ms: u64,
}

impl AppearanceCrashRequest {
    pub fn validate(&self) -> Result<(), String> {
        if ThemeName::new(&self.theme)?.is_original() {
            return Err("Recovery never abandons Original.".into());
        }
        if self.desktop_build_id.is_empty()
            || self.desktop_build_id.len() > MAX_BUILD_ID_BYTES
            || !self
                .desktop_build_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err("The desktop build identity is invalid.".into());
        }
        if self.recovered_unix_ms == 0 {
            return Err("The appearance recovery time is missing.".into());
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<String, String> {
        self.validate()?;
        let encoded = serde_json::to_string(self).map_err(|error| error.to_string())?;
        if encoded.len() > MAX_ENCODED_BYTES {
            return Err("The appearance crash request is too large.".into());
        }
        Ok(encoded)
    }

    pub fn decode(encoded: &str) -> Result<Self, String> {
        if encoded.len() > MAX_ENCODED_BYTES {
            return Err("The appearance crash request is too large.".into());
        }
        let request: Self = serde_json::from_str(encoded).map_err(|error| error.to_string())?;
        request.validate()?;
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(theme: &str, build: &str, at: u64) -> AppearanceCrashRequest {
        AppearanceCrashRequest {
            theme: theme.to_owned(),
            desktop_build_id: build.to_owned(),
            recovered_unix_ms: at,
        }
    }

    #[test]
    fn an_appearance_crash_request_is_a_small_closed_round_trip() {
        for theme in ["paper", "repository:assets:neon"] {
            let request = request(theme, "0123456789abcdef", 1_790_000_000_123);
            let encoded = request.encode().unwrap();
            assert_eq!(AppearanceCrashRequest::decode(&encoded).unwrap(), request);
        }
        assert!(AppearanceCrashRequest::decode(
            r#"{"theme":"paper","desktop_build_id":"b","recovered_unix_ms":1,"extra":1}"#
        )
        .is_err());
    }

    #[test]
    fn an_appearance_crash_request_refuses_original_and_unsafe_values() {
        for refused in [
            request("original", "build-1", 1),
            request("bad\nname", "build-1", 1),
            request("repository:../x", "build-1", 1),
            request("paper", "../build", 1),
            request("paper", "", 1),
            request("paper", "build-1", 0),
        ] {
            assert!(refused.encode().is_err(), "accepted {refused:?}");
        }
    }
}
