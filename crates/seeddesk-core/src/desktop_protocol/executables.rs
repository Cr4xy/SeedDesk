//! Broker-owned executable custody for commands consumed after their caller exits.
use super::*;

pub const MAX_PREPARED_EXECUTABLES: usize = 64;
pub const MAX_PREPARED_EXECUTABLE_BYTES: usize = 8 * 1024;
pub const MAX_PREPARED_EXECUTABLE_TOTAL_BYTES: usize =
    2 + MAX_PREPARED_EXECUTABLES * (MAX_PREPARED_EXECUTABLE_BYTES + 1);
pub const MAX_EXECUTABLE_LEASE_MICROS: u64 = 60_000_000;
pub const MAX_EXECUTABLE_LEASE_PATH_BYTES: usize = 1024;
pub const MAX_EXECUTABLE_LEASE_ERROR_BYTES: usize = 1024;

/// Allocate once when policy admits a preparation, never on a read or retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExecutableRequestId([u8; 32]);

impl ExecutableRequestId {
    pub fn allocate() -> Self {
        let mut value = [0; 32];
        uuid::Uuid::new_v4().simple().encode_lower(&mut value);
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("executable request identity is canonical ASCII")
    }
}

impl Serialize for ExecutableRequestId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ExecutableRequestId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if !executable_session_identity(&value) {
            return Err(serde::de::Error::custom(
                "invalid executable preparation identity",
            ));
        }
        let mut encoded = [0; 32];
        encoded.copy_from_slice(value.as_bytes());
        Ok(Self(encoded))
    }
}

fn executable_session_identity(value: &str) -> bool {
    value.len() == 32
        && value.bytes().any(|byte| byte != b'0')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The broker mints its namespace once and never reuses an allocation serial.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableLeaseRef {
    pub session: String,
    pub serial: u64,
}

pub fn validate_executable_lease_ref(reference: &ExecutableLeaseRef) -> Result<()> {
    if !executable_session_identity(&reference.session) || reference.serial == 0 {
        bail!("executable lease reference has no broker allocation identity");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableSourceIdentity {
    pub build_id: String,
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreparedExecutableState {
    Prepared {
        path: String,
    },
    /// The pathname remains held internally; no second launch is authorized.
    Dispatched,
    /// Cleanup still owns the file. This result cannot be acknowledged away.
    Retiring {
        reason: String,
    },
    Failed {
        reason: String,
    },
    Expired,
    Released,
}

impl PreparedExecutableState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Failed { .. } | Self::Expired | Self::Released)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedExecutable {
    pub request: ExecutableRequestId,
    pub reference: ExecutableLeaseRef,
    pub application_id: String,
    pub source: ExecutableSourceIdentity,
    /// Absolute CLOCK_MONOTONIC microseconds; healthy reload never renews it.
    pub expires_monotonic_micros: u64,
    pub result: PreparedExecutableState,
}

pub fn validate_prepared_executables(records: &[PreparedExecutable]) -> Result<()> {
    if records.len() > MAX_PREPARED_EXECUTABLES {
        bail!("too many retained executable preparations");
    }
    let mut requests = BTreeSet::new();
    let mut references = BTreeSet::new();
    let mut total = 2_usize;
    for record in records {
        validate_executable_lease_ref(&record.reference)?;
        applications::validate_identifier(&record.application_id, "prepared application")?;
        validate_build_identity(&record.source.build_id)?;
        if record.source.device == 0
            || record.source.inode == 0
            || record.expires_monotonic_micros == 0
            || !requests.insert(record.request)
            || !references.insert(&record.reference)
        {
            bail!("executable preparation has invalid or duplicate ownership");
        }
        match &record.result {
            PreparedExecutableState::Prepared { path } => {
                if path.len() > MAX_EXECUTABLE_LEASE_PATH_BYTES
                    || path.chars().any(char::is_control)
                    || !Path::new(path).is_absolute()
                    || Path::new(path).components().any(|part| {
                        matches!(
                            part,
                            std::path::Component::ParentDir | std::path::Component::CurDir
                        )
                    })
                {
                    bail!("prepared executable has an invalid allocation path");
                }
            }
            PreparedExecutableState::Retiring { reason }
            | PreparedExecutableState::Failed { reason }
                if reason.is_empty()
                    || reason.len() > MAX_EXECUTABLE_LEASE_ERROR_BYTES
                    || reason.chars().any(char::is_control) =>
            {
                bail!("executable preparation has an invalid bounded failure");
            }
            _ => {}
        }
        let bytes = serde_json::to_vec(record)?.len();
        if bytes > MAX_PREPARED_EXECUTABLE_BYTES {
            bail!("executable preparation exceeds its encoded record bound");
        }
        total = total
            .checked_add(bytes + 1)
            .context("executable snapshot byte overflow")?;
    }
    if total > MAX_PREPARED_EXECUTABLE_TOTAL_BYTES {
        bail!("executable preparation snapshot exceeds its encoded byte bound");
    }
    Ok(())
}

pub fn validate_executable_expiry(expires: u64, now: u64) -> Result<()> {
    let remaining = expires
        .checked_sub(now)
        .filter(|left| *left > 0)
        .context("executable preparation deadline has already expired")?;
    if remaining > MAX_EXECUTABLE_LEASE_MICROS {
        bail!("executable preparation exceeds the broker's finite custody ceiling");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(serial: u64) -> PreparedExecutable {
        PreparedExecutable {
            request: ExecutableRequestId::allocate(),
            reference: ExecutableLeaseRef {
                session: "1".repeat(32),
                serial,
            },
            application_id: "future-command".to_owned(),
            source: ExecutableSourceIdentity {
                build_id: "fixture-build".to_owned(),
                device: 1,
                inode: 2,
            },
            expires_monotonic_micros: 1000,
            result: PreparedExecutableState::Prepared {
                path: format!("/owned/{serial}/executable"),
            },
        }
    }

    #[test]
    fn prepared_executable_wire_is_pinned_to_its_compatibility_identity() {
        // When changing the wire format intentionally, bump the API/schema and update this fixture
        // in place; never add a second fixture.
        let expected: serde_json::Value =
            serde_json::from_str(include_str!("tests/executable-wire.json")).unwrap();
        let mut actual = record(7);
        actual.request = serde_json::from_value(serde_json::json!("1".repeat(32))).unwrap();
        actual.reference.session = "2".repeat(32);
        assert_eq!(
            serde_json::json!({
                "api_version": DESKTOP_API_VERSION, "state_schema": DESKTOP_STATE_SCHEMA,
                "prepared_executable": actual,
            }),
            expected
        );
    }

    #[test]
    fn prepared_executable_wire_ownership_bounds_and_deadlines() {
        let first = record(1);
        let action = DesktopAction::PrepareExecutable {
            request: first.request,
            application_id: first.application_id.clone(),
            expires_monotonic_micros: first.expires_monotonic_micros,
        };
        let encoded = serde_json::to_value(&action).unwrap();
        assert_eq!(
            serde_json::from_value::<DesktopAction>(encoded.clone()).unwrap(),
            action
        );
        let mut unknown = encoded;
        unknown["unrecognized"] = serde_json::json!(true);
        assert!(serde_json::from_value::<DesktopAction>(unknown).is_err());

        let mut state_wire = serde_json::to_value(super::super::state::state()).unwrap();
        state_wire
            .as_object_mut()
            .unwrap()
            .remove("prepared_executables");
        assert!(serde_json::from_value::<DesktopState>(state_wire).is_err());
        let release = DesktopAction::ReleaseExecutable {
            reference: first.reference.clone(),
        };
        assert_eq!(
            serde_json::from_value::<DesktopAction>(serde_json::to_value(&release).unwrap())
                .unwrap(),
            release
        );

        for invalid in [
            "0".repeat(32),
            "a".repeat(31),
            "A".repeat(32),
            "g".repeat(32),
        ] {
            assert!(
                serde_json::from_value::<ExecutableRequestId>(serde_json::json!(invalid)).is_err()
            );
            let mut bad = first.clone();
            bad.reference.session = invalid;
            assert!(validate_prepared_executables(&[bad]).is_err());
        }
        assert!(validate_prepared_executables(&[first.clone(), first.clone()]).is_err());
        let mut same_ref = record(1);
        assert!(validate_prepared_executables(&[first.clone(), same_ref.clone()]).is_err());
        same_ref.reference.serial = 2;
        same_ref.request = first.request;
        assert!(validate_prepared_executables(&[first, same_ref]).is_err());

        let mut records: Vec<_> = (1..=MAX_PREPARED_EXECUTABLES as u64).map(record).collect();
        for result in [
            PreparedExecutableState::Failed {
                reason: "\\".repeat(MAX_EXECUTABLE_LEASE_ERROR_BYTES),
            },
            PreparedExecutableState::Retiring {
                reason: "\"".repeat(MAX_EXECUTABLE_LEASE_ERROR_BYTES),
            },
            PreparedExecutableState::Expired,
            PreparedExecutableState::Released,
        ] {
            for r in &mut records {
                r.result = result.clone();
            }
            validate_prepared_executables(&records).unwrap();
            assert!(
                serde_json::to_vec(&records).unwrap().len() <= MAX_PREPARED_EXECUTABLE_TOTAL_BYTES
            );
        }
        records.push(record(MAX_PREPARED_EXECUTABLES as u64 + 1));
        assert!(validate_prepared_executables(&records).is_err());
        let mut oversized = record(1);
        oversized.result = PreparedExecutableState::Failed {
            reason: "x".repeat(MAX_EXECUTABLE_LEASE_ERROR_BYTES + 1),
        };
        assert!(validate_prepared_executables(&[oversized]).is_err());

        for (expires, now, ok) in [
            (101, 100, true),
            (100 + MAX_EXECUTABLE_LEASE_MICROS, 100, true),
            (u64::MAX, u64::MAX - 1, true),
            (0, 100, false),
            (99, 100, false),
            (100, 100, false),
            (101 + MAX_EXECUTABLE_LEASE_MICROS, 100, false),
            (u64::MAX, 100, false),
            (1, u64::MAX, false),
        ] {
            assert_eq!(validate_executable_expiry(expires, now).is_ok(), ok);
        }
    }
}
