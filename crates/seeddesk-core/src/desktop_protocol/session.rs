use super::*;

use super::applications::validate_identifier;

use std::io::{self, Write as _};

use crate::authentication::NoDumpBytes;

/// Canonical case-sensitive identity for login manager, `XDG_CURRENT_DESKTOP`, and child env;
/// SeedDesk has no compatibility alias, and desktop-entry visibility compares it byte-for-byte.
pub const SEEDDESK_DESKTOP_IDENTITY: &str = "SeedDesk";

pub const MAX_APPLICATION_INHIBITOR_GROUPS: usize = MAX_APPLICATIONS * 31;
pub const MAX_APPLICATION_PARTICIPANT_GROUPS: usize = MAX_APPLICATIONS * 7;
pub const MAX_APPLICATION_SESSION_CONTROL_ITEMS: usize = 4_096;
/// Max bytes per PAM answer (echo on or off); oversized answers are refused with
/// [`CredentialFault::SecretTooLong`] rather than truncated into a different prefix.
pub const MAX_SESSION_SECRET_BYTES: usize = 256;
/// Maximum bytes in one message PAM sends the desktop to draw. Long enough for
/// the sentence a hardware module prints while it waits for a finger or a card,
/// short enough that no module can make the lock screen unbounded.
pub const MAX_SESSION_PROMPT_BYTES: usize = 2048;
/// Maximum messages one attempt may produce. A stack running out of them ends
/// the attempt rather than talking to the screen forever.
pub const MAX_SESSION_PROMPTS: u64 = 64;

/// Zeroed no-dump PAM answer; never copy as_str() into heap/format strings or logs.
pub struct SessionResponse(Option<NoDumpBytes>);

impl SessionResponse {
    /// The empty answer, which a device prompt or a cancelled field sends.
    pub const fn empty() -> Self {
        Self(None)
    }

    /// Copies `text` into a no-dump page (empty -> [`Self::empty`], >[`MAX_SESSION_SECRET_BYTES`]
    /// -> `InvalidInput`); control chars pass through because the broker validates wire data.
    pub fn copy_of(text: &str) -> io::Result<Self> {
        if text.is_empty() {
            return Ok(Self::empty());
        }
        if text.len() > MAX_SESSION_SECRET_BYTES {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut page = NoDumpBytes::new()?;
        page.write_all(text.as_bytes())?;
        Ok(Self(Some(page)))
    }

    pub fn as_str(&self) -> &str {
        let bytes = self.0.as_deref().unwrap_or_default();
        // SAFETY: only `copy_of` writes the page, and it writes all of one
        // `&str`, so the bytes are whole UTF-8.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }
}

impl Serialize for SessionResponse {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SessionResponse {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Answer;
        impl Answer {
            fn bounded<E: serde::de::Error>(text: &str) -> std::result::Result<SessionResponse, E> {
                if text.len() > MAX_SESSION_SECRET_BYTES || text.contains('\0') {
                    return Err(E::custom("authentication response exceeds its bounds"));
                }
                SessionResponse::copy_of(text).map_err(|_| {
                    E::custom("no private memory was available for an authentication response")
                })
            }
        }
        impl serde::de::Visitor<'_> for Answer {
            type Value = SessionResponse;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an authentication response")
            }

            fn visit_str<E: serde::de::Error>(
                self,
                text: &str,
            ) -> std::result::Result<Self::Value, E> {
                Self::bounded(text)
            }

            fn visit_string<E: serde::de::Error>(
                self,
                mut text: String,
            ) -> std::result::Result<Self::Value, E> {
                let response = Self::bounded(&text);
                crate::authentication::wipe(&mut text);
                response
            }
        }
        deserializer.deserialize_str(Answer)
    }
}

impl Clone for SessionResponse {
    fn clone(&self) -> Self {
        // Cloning a `String` aborts when no memory is left; this is the same
        // case, a process that cannot map one more page.
        Self::copy_of(self.as_str()).expect("a page for a copied authentication response")
    }
}

impl PartialEq for SessionResponse {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SessionResponse {}

impl std::fmt::Debug for SessionResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionResponse([redacted])")
    }
}

/// Closed set mapping to fixed per-account PAM services so generations cannot choose a PAM stack;
/// devices run in separate transactions so waiting for a touch never delays passphrase entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCredential {
    #[default]
    Password,
    Fingerprint,
    SecurityKey,
}

impl SessionCredential {
    pub const ALL: [Self; 3] = [Self::Password, Self::Fingerprint, Self::SecurityKey];

    pub const fn index(self) -> usize {
        match self {
            Self::Password => 0,
            Self::Fingerprint => 1,
            Self::SecurityKey => 2,
        }
    }

    /// The name the broker hands its helper on the command line.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Fingerprint => "fingerprint",
            Self::SecurityKey => "security-key",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|credential| credential.name() == name)
    }

    pub const fn is_device(self) -> bool {
        !matches!(self, Self::Password)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionPromptStyle {
    Masked,
    /// Ask, and show what is typed. Modules use it for the answers that are not
    /// secret — which reader to use, which of several tokens is present.
    Visible,
    /// Say something and expect no answer. This is where "Touch your security
    /// key" arrives, and the desktop must keep it readable while the module
    /// waits for the device.
    Information,
    Error,
}
/// Untrusted PAM module prompt; `serial` starts at 1 and never repeats within an attempt so replies
/// quoting another serial are refused instead of reaching a different waiting module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPrompt {
    pub serial: u64,
    pub style: SessionPromptStyle,
    pub text: String,
}
impl SessionPrompt {
    /// Validates a prompt for lock-screen rendering; rejects control characters other than `\n` and
    /// `\t` to block escape-sequence injection from PAM modules.
    pub fn valid(&self) -> bool {
        self.serial > 0
            && self.serial <= MAX_SESSION_PROMPTS
            && self.text.len() <= MAX_SESSION_PROMPT_BYTES
            && !self
                .text
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
    }
}
/// Max reported idle-inhibitor identities: [`MAX_APPLICATIONS`] plus one entry for clients not
/// matched to a registered launch.
pub const MAX_IDLE_INHIBITOR_APPLICATIONS: usize = MAX_APPLICATIONS + 1;

/// Maximum inhibitors one application launch may ask the broker to report.
/// Both the D-Bus compatibility service and the native Wayland protocol apply
/// this limit before a count reaches the generation.
pub const MAX_IDLE_INHIBITORS_PER_APPLICATION: u32 = 64;
/// Broker-owned application environment entry naming the authenticated socket
/// a private-bus helper keeps open for its whole lifetime.
pub const IDLE_INHIBITOR_BROKER_ENV: &str = "SEEDDESK_IDLE_INHIBITOR_SOCKET";
/// Version byte which begins the helper's bounded count stream.
pub const IDLE_INHIBITOR_WIRE_VERSION: u8 = 1;
/// Inhibitors grouped by trusted launch registry ID (never a D-Bus-supplied name); reason strings
/// stay in the private-bus service and never enter content-free broker diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationInhibitor {
    pub application_id: String,
    pub flags: u32,
    pub count: u32,
}

/// Equivalent GNOME end-session clients from one trusted application launch,
/// grouped so a bounded canonical state does not carry private D-Bus senders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationEndSessionParticipant {
    pub application_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction: Option<u64>,
    pub state: ParticipantState,
    pub count: u32,
}

/// Broker-owned session participation from apps' private D-Bus services; deliberately policy-free
/// so generations decide flag blocking and query-to-end transitions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationSessionControl {
    pub inhibitors: Vec<ApplicationInhibitor>,
    pub participants: Vec<ApplicationEndSessionParticipant>,
    /// More authenticated records existed than the bounded canonical
    /// inventory could represent. Generations must treat this as an unresolved
    /// blocker; a user can still choose an explicit override.
    pub capacity_exhausted: bool,
}

/// Content-free timestamp of last physical input; broker-owned (only it sees libinput and
/// `CLOCK_MONOTONIC` across app-consumed events) while idle thresholds stay generation policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopActivity {
    /// Advances for each physical key, pointer motion, button, or scroll
    /// event. It lets a generation distinguish fresh input from another
    /// reading of the same elapsed interval.
    pub serial: u64,
    /// Microseconds on `CLOCK_MONOTONIC` since the event named by `serial`.
    pub idle_micros: u64,
}

/// Idle inhibitors keyed by trusted launch ID (or `None` if unidentified); carries no app-supplied
/// names or reasons so user content stays inside the supplying connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationIdleInhibitor {
    #[serde(deserialize_with = "Option::deserialize")]
    pub application_id: Option<String>,
    pub count: u32,
}
/// Final outcome of one PAM transaction; deliberately a closed set with no free text so PAM details
/// never leak onto a photographable lock screen (module text uses [`SessionPrompt`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AuthenticationOutcome {
    /// Unlock granted only after auth, account policy, PAM cleanup, and helper exit all succeed
    /// while the attempt is still current; anything less fails below.
    Accepted,
    /// PAM refused; `retry_after_micros` is the broker's growing floor *on top of* PAM's own
    /// in-attempt delay and lockout counters, not a replacement for them.
    Rejected {
        retry_after_micros: u64,
    },
    /// Nothing was attempted, because an earlier transaction has not finished
    /// or its floor has not run out. Nothing was guessed and nothing was read.
    Deferred {
        retry_after_micros: u64,
    },
    Faulted {
        fault: CredentialFault,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialFault {
    /// Authentication succeeded and account policy still said no: the account
    /// is expired, out of hours, or otherwise not one this machine will let in
    /// right now. Retyping anything cannot change it.
    AccountRefused,
    /// Account token expired and must be replaced; lock-screen unlock deliberately refuses password
    /// changes, so this reports the block rather than starting a change flow.
    TokenExpired,
    /// The stack's own retry limit is used up. The machine, not this desktop,
    /// decides when that clears.
    AttemptsExceeded,
    /// The person walked away from the conversation, or the desktop that was
    /// holding it was replaced. Either way nothing was unlocked.
    Cancelled,
    TimedOut,
    /// Response exceeded MAX_SESSION_SECRET_BYTES or contained a NUL byte.
    SecretTooLong,
    /// Auth could not run or be trusted (missing PAM service, unloadable module, non-standard
    /// conversation style, or helper failure); never indicates wrong credentials.
    Unreadable,
    /// The supervisor could not start or complete the helper, including when
    /// its login ended. This is not a PAM-policy or password refusal.
    HelperFailed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionDirective {
    PowerOff,
    Reboot,
    EndSession,
}
pub(super) fn validate_application_session_control(
    control: &ApplicationSessionControl,
) -> Result<()> {
    if control.inhibitors.len() > MAX_APPLICATION_INHIBITOR_GROUPS
        || control.participants.len() > MAX_APPLICATION_PARTICIPANT_GROUPS
    {
        bail!("broker-owned application session-control inventory exceeds its group limit");
    }
    let mut inhibitor_groups = std::collections::BTreeSet::new();
    let mut items = 0usize;
    for inhibitor in &control.inhibitors {
        validate_identifier(&inhibitor.application_id, "session-control application")?;
        if inhibitor.count == 0
            || inhibitor.flags == 0
            || inhibitor.flags & !SESSION_MANAGER_INHIBIT_FLAGS != 0
            || !inhibitor_groups.insert((&inhibitor.application_id, inhibitor.flags))
        {
            bail!("broker-owned application inhibitor group is invalid or duplicated");
        }
        items = items
            .checked_add(inhibitor.count as usize)
            .context("broker-owned application session-control count overflows")?;
    }
    let mut participant_groups = std::collections::BTreeSet::new();
    for participant in &control.participants {
        validate_identifier(&participant.application_id, "end-session application")?;
        let active = !matches!(participant.state, ParticipantState::Registered);
        if participant.count == 0
            || active != participant.transaction.is_some()
            || !participant_groups.insert((
                &participant.application_id,
                participant.transaction,
                participant.state,
            ))
        {
            bail!("broker-owned end-session participant group is invalid or duplicated");
        }
        items = items
            .checked_add(participant.count as usize)
            .context("broker-owned application session-control count overflows")?;
    }
    if items > MAX_APPLICATION_SESSION_CONTROL_ITEMS {
        bail!("broker-owned application session-control inventory exceeds its item limit");
    }
    Ok(())
}

pub fn validate_idle_inhibitors(inhibitors: &[ApplicationIdleInhibitor]) -> Result<()> {
    if inhibitors.len() > MAX_IDLE_INHIBITOR_APPLICATIONS {
        bail!(
            "desktop reports {} idle-inhibitor application entries, above the {}-entry limit",
            inhibitors.len(),
            MAX_IDLE_INHIBITOR_APPLICATIONS
        );
    }
    let mut identities = BTreeSet::new();
    for inhibitor in inhibitors {
        if inhibitor.count == 0 || inhibitor.count > MAX_IDLE_INHIBITORS_PER_APPLICATION {
            bail!(
                "desktop idle-inhibitor count {} is outside 1..={}",
                inhibitor.count,
                MAX_IDLE_INHIBITORS_PER_APPLICATION
            );
        }
        if let Some(application_id) = &inhibitor.application_id {
            validate_identifier(application_id, "idle-inhibitor application identity")?;
        }
        if !identities.insert(inhibitor.application_id.as_deref()) {
            bail!(
                "desktop reports idle-inhibitor application identity {:?} more than once",
                inhibitor.application_id
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authentication::excluded_from_core_dumps;
    use crate::desktop_protocol::state::state;

    #[test]
    fn a_response_travels_as_the_json_string_of_its_text() {
        for text in ["", "plain", "quote\"and\\slash", "tab\tinside", "é✓"] {
            let response = SessionResponse::copy_of(text).unwrap();
            let encoded = serde_json::to_string(&response).unwrap();
            assert_eq!(encoded, serde_json::to_string(text).unwrap());
            let decoded: SessionResponse = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded.as_str(), text);
            assert_eq!(decoded, response);
        }
    }

    #[test]
    fn a_response_lives_in_a_page_left_out_of_core_dumps() {
        let response = SessionResponse::copy_of("fixture-typed-answer").unwrap();
        assert!(excluded_from_core_dumps(response.as_str().as_ptr()));
        let copy = response.clone();
        assert!(excluded_from_core_dumps(copy.as_str().as_ptr()));
        let decoded: SessionResponse = serde_json::from_str("\"fixture-typed-answer\"").unwrap();
        assert!(excluded_from_core_dumps(decoded.as_str().as_ptr()));

        let empty = SessionResponse::copy_of("").unwrap();
        assert!(empty.is_empty());
        assert!(empty.0.is_none(), "the empty answer maps nothing");
        assert!(SessionResponse::empty().0.is_none());
        assert!(
            SessionResponse::copy_of(&"a".repeat(MAX_SESSION_SECRET_BYTES + 1)).is_err(),
            "an answer longer than the wire carries is refused"
        );
        assert_eq!(
            SessionResponse::copy_of("tab\tinside").unwrap().as_str(),
            "tab\tinside",
            "control characters are the broker's to judge"
        );
    }
    #[test]
    fn session_inhibitors_activity_and_application_session_control_ownership() {
        let valid = vec![
            ApplicationIdleInhibitor {
                application_id: Some("reader".to_owned()),
                count: 2,
            },
            ApplicationIdleInhibitor {
                application_id: None,
                count: 1,
            },
        ];
        validate_idle_inhibitors(&valid).unwrap();
        for count in [0, MAX_IDLE_INHIBITORS_PER_APPLICATION + 1] {
            let mut bad = valid.clone();
            bad[0].count = count;
            assert!(validate_idle_inhibitors(&bad).is_err());
        }
        let mut dup = valid.clone();
        dup.push(valid[0].clone());
        assert!(validate_idle_inhibitors(&dup).is_err());
        let too_many: Vec<_> = (0..=MAX_IDLE_INHIBITOR_APPLICATIONS)
            .map(|i| ApplicationIdleInhibitor {
                application_id: Some(format!("application-{i}")),
                count: 1,
            })
            .collect();
        assert!(validate_idle_inhibitors(&too_many).is_err());

        let mut before = state();
        before.activity = DesktopActivity {
            serial: 8,
            idle_micros: 900,
        };
        before.idle_inhibitors = vec![ApplicationIdleInhibitor {
            application_id: Some("reader".to_owned()),
            count: 1,
        }];
        before.application_session_control = ApplicationSessionControl {
            inhibitors: vec![ApplicationInhibitor {
                application_id: "terminal".to_owned(),
                flags: crate::session_control::INHIBIT_LOGOUT,
                count: 2,
            }],
            participants: vec![ApplicationEndSessionParticipant {
                application_id: "terminal".to_owned(),
                transaction: Some(7),
                state: ParticipantState::QueryPending,
                count: 1,
            }],
            capacity_exhausted: true,
        };
        let handed = before.for_generation();
        assert_eq!(
            (handed.activity, &handed.idle_inhibitors),
            (before.activity, &before.idle_inhibitors)
        );
        validate_migration(&before, &before).unwrap();
        for mutate in [
            (|s: &mut DesktopState| s.activity.serial += 1) as fn(&mut DesktopState),
            |s| s.idle_inhibitors.clear(),
            |s| s.application_session_control.inhibitors[0].count = 1,
        ] {
            let mut edited = before.clone();
            mutate(&mut edited);
            assert!(validate_migration(&before, &edited).is_err());
        }
        let mut overfilled = before.clone();
        overfilled.application_session_control.inhibitors[0].count =
            u32::try_from(MAX_APPLICATION_SESSION_CONTROL_ITEMS + 1).unwrap();
        assert!(validate_migration(&overfilled, &overfilled).is_err());
        let mut malformed = before;
        malformed.application_session_control.participants[0].transaction = None;
        assert!(validate_migration(&malformed, &malformed).is_err());
    }
}
