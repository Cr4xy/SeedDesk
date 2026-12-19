//! Wire model and domain types for the Installations page (`seeddesk-saved-build`).

use std::collections::HashSet;

use serde::Deserialize;

const MAX_TIMESTAMP_BYTES: usize = 64;
const MAX_BUILD_ID_BYTES: usize = 128;
const MAX_SUBJECT_BYTES: usize = 160;
pub(super) const MAX_DETAIL_BYTES: usize = 1024;
/// Maximum trailing non-empty lines retained from helper error/recovery output
/// so verbose package-manager warnings never push recovery commands off screen.
pub(super) const MAX_DETAIL_LINES: usize = 5;
pub(super) const MAX_SUCCESS_BYTES: usize = 512;
/// Maximum saved builds shown to keep form row count comfortably bounded.
pub(super) const MAX_DISPLAYED_SAVED_BUILDS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Acceptance {
    Gated,
    Ungated,
    Dirty,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SavedBuildEntry {
    pub saved_build_id: String,
    pub root_state_id: String,
    pub first_ran_at: String,
    pub last_ran_at: String,
    pub build_id: String,
    pub commit_subject: String,
    pub acceptance: Acceptance,
    pub is_active: bool,
    pub is_pinned_loaded: bool,
    pub requires_root_switch: bool,
    pub root_state_available: bool,
    pub root_state_pending: bool,
    pub root_state_unverified: bool,
    pub in_live_session: bool,
    pub live_restart_supported: bool,
    pub spoken_login_contracts: Vec<u32>,
}

impl SavedBuildEntry {
    #[must_use]
    pub fn display_first_ran_at(&self) -> String {
        sanitize_single_line(&self.first_ran_at, MAX_TIMESTAMP_BYTES)
    }

    #[must_use]
    pub fn display_last_ran_at(&self) -> String {
        sanitize_single_line(&self.last_ran_at, MAX_TIMESTAMP_BYTES)
    }

    /// Short display form of `build_id` (first 12 characters plus any `-dirty`
    /// suffix, matching human CLI displays), sanitized for catalog formatting.
    #[must_use]
    pub fn short_build_id(&self) -> String {
        let clean = sanitize_single_line(&self.build_id, MAX_BUILD_ID_BYTES);
        if let Some(prefix) = clean.strip_suffix("-dirty") {
            let short: String = prefix.chars().take(12).collect();
            format!("{short}-dirty")
        } else {
            clean.chars().take(12).collect()
        }
    }

    #[must_use]
    pub fn display_subject(&self) -> String {
        sanitize_single_line(&self.commit_subject, MAX_SUBJECT_BYTES)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub root_state_pending: bool,
    pub root_state_unverified: bool,
    pub in_live_session: bool,
    pub saved_builds: Vec<SavedBuildEntry>,
}

#[derive(Debug, Deserialize)]
struct ListPayload {
    version: u32,
    root_state_pending: bool,
    root_state_unverified: bool,
    in_live_session: bool,
    saved_builds: Vec<SavedBuildEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    List,
    Load {
        saved_build_id: String,
        requires_root_switch: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusMessage {
    Prepared,
    SwitchCompleted,
    HelperOutput(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    HelperMissing,
    InvalidOutput,
    /// PolicyKit authorization did not complete without modifying host state.
    /// Carries optional terminal/TTY fallback instructions when no graphical
    /// authentication agent handled the request (exit 127).
    AuthorizationCancelled(Option<String>),
    CommandFailed(String),
    TimedOut,
    Transport,
}

/// Parse and validate `seeddesk-saved-build list --json` output, sorting newest
/// `first_ran_at` first (tie-broken descending by `saved_build_id`).
pub(super) fn parse_list_json(bytes: &[u8]) -> Result<Snapshot, Failure> {
    let mut payload: ListPayload =
        serde_json::from_slice(bytes).map_err(|_| Failure::InvalidOutput)?;
    if payload.version != 1 {
        return Err(Failure::InvalidOutput);
    }
    let mut seen_ids = HashSet::with_capacity(payload.saved_builds.len());
    for saved_build in &payload.saved_builds {
        if !is_valid_hex64(&saved_build.saved_build_id)
            || !seen_ids.insert(saved_build.saved_build_id.as_str())
            || (!saved_build.root_state_id.is_empty()
                && !is_valid_hex64(&saved_build.root_state_id))
            || !is_valid_bounded_line(&saved_build.first_ran_at, MAX_TIMESTAMP_BYTES)
            || !is_valid_bounded_line(&saved_build.last_ran_at, MAX_TIMESTAMP_BYTES)
            || !is_valid_bounded_line(&saved_build.build_id, MAX_BUILD_ID_BYTES)
        {
            return Err(Failure::InvalidOutput);
        }
    }
    payload.saved_builds.sort_by(|a, b| {
        b.first_ran_at
            .cmp(&a.first_ran_at)
            .then_with(|| b.saved_build_id.cmp(&a.saved_build_id))
    });
    Ok(Snapshot {
        root_state_pending: payload.root_state_pending,
        root_state_unverified: payload.root_state_unverified,
        in_live_session: payload.in_live_session,
        saved_builds: payload.saved_builds,
    })
}

pub(super) fn is_valid_hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_bounded_line(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

pub(super) fn sanitize_single_line(raw: &str, max_bytes: usize) -> String {
    let first_line = raw.lines().next().unwrap_or("");
    let cleaned: String = first_line
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    truncate_utf8(&cleaned, max_bytes)
}

/// Sanitize multiline helper output keeping only the trailing `max_lines` non-empty lines within
/// `max_bytes` UTF-8 bytes so verbose package-manager preambles never crowd out final status or
/// recovery commands.
pub(super) fn sanitize_multiline_tail(raw: &str, max_bytes: usize, max_lines: usize) -> String {
    if max_bytes == 0 || max_lines == 0 {
        return String::new();
    }
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<String> = normalized
        .split('\n')
        .map(|line| {
            line.chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let start_line = lines.len().saturating_sub(max_lines);
    let joined = lines[start_line..].join("\n");
    if joined.len() <= max_bytes {
        return joined;
    }
    let mut start = joined.len().saturating_sub(max_bytes);
    while start < joined.len() && !joined.is_char_boundary(start) {
        start += 1;
    }
    let tail = &joined[start..];
    if let Some(newline) = tail.find('\n') {
        let after = tail[newline + 1..].trim_end();
        if !after.trim().is_empty() {
            return after.to_owned();
        }
    }
    tail.trim().to_owned()
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}
