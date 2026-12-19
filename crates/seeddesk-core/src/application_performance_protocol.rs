//! Generic, authenticated application performance reporting.
//!
//! The client chooses only a fixed phase and bounded numeric aggregate. The
//! stable broker derives the immutable application identity from the Wayland
//! client it launched, so no user content can enter the world-readable
//! performance record through this protocol. A supporting application may
//! also describe a bounded set of live process roots using this file's fixed
//! role vocabulary. Those identities are transient input: the broker verifies
//! their launch lineage and start time, then writes only aggregate resources.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub mod interactions;
pub mod operations;

/// Part of the private Wayland wire format; keep discriminant values fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u32)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationProcessRole {
    Frontend = 1,
    GuardianChatHost = 2,
    Provider = 3,
    AuthoritativeGate = 4,
    DiagnosticGate = 5,
}

impl ApplicationProcessRole {
    #[must_use]
    const fn from_wire(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Frontend),
            2 => Some(Self::GuardianChatHost),
            3 => Some(Self::Provider),
            4 => Some(Self::AuthoritativeGate),
            5 => Some(Self::DiagnosticGate),
            _ => None,
        }
    }
}

/// Deliberately non-serializable: PIDs/start ticks must never enter retained performance records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplicationProcessRoleRoot {
    pub role: ApplicationProcessRole,
    pub pid: u32,
    pub start_ticks: u64,
}

/// One role root occupies four bytes each for role and PID, then eight start
/// ticks. The compact fixed record keeps one atomic Wayland request well below
/// its message limit.
pub const APPLICATION_PROCESS_ROLE_ROOT_BYTES: usize = 16;
/// The maximum roots one application may publish at once. Roots beyond this
/// cannot enlarge broker state or sampling work; their processes remain in the
/// application's `unknown` role subtotal.
pub const MAX_APPLICATION_PROCESS_ROLE_ROOTS: usize = 128;

/// Encode an atomic role-root replacement for the private Wayland request; duplicate PIDs are
/// rejected even with different start ticks since a PID names one live identity.
#[must_use]
pub fn encode_process_role_roots(roots: &[ApplicationProcessRoleRoot]) -> Option<Vec<u8>> {
    if roots.len() > MAX_APPLICATION_PROCESS_ROLE_ROOTS {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut encoded = Vec::with_capacity(
        roots
            .len()
            .checked_mul(APPLICATION_PROCESS_ROLE_ROOT_BYTES)?,
    );
    for root in roots {
        if root.pid == 0 || root.start_ticks == 0 || !seen.insert(root.pid) {
            return None;
        }
        encoded.extend_from_slice(&(root.role as u32).to_le_bytes());
        encoded.extend_from_slice(&root.pid.to_le_bytes());
        encoded.extend_from_slice(&root.start_ticks.to_le_bytes());
    }
    Some(encoded)
}

/// Decode one role-root replacement, refusing malformed, ambiguous, or
/// oversized input before it can reach broker state.
#[must_use]
pub fn decode_process_role_roots(encoded: &[u8]) -> Option<Vec<ApplicationProcessRoleRoot>> {
    if !encoded
        .len()
        .is_multiple_of(APPLICATION_PROCESS_ROLE_ROOT_BYTES)
    {
        return None;
    }
    let count = encoded.len() / APPLICATION_PROCESS_ROLE_ROOT_BYTES;
    if count > MAX_APPLICATION_PROCESS_ROLE_ROOTS {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut roots = Vec::with_capacity(count);
    for entry in encoded.as_chunks::<APPLICATION_PROCESS_ROLE_ROOT_BYTES>().0 {
        let role =
            ApplicationProcessRole::from_wire(u32::from_le_bytes(entry[0..4].try_into().ok()?))?;
        let pid = u32::from_le_bytes(entry[4..8].try_into().ok()?);
        let start_ticks = u64::from_le_bytes(entry[8..16].try_into().ok()?);
        if pid == 0 || start_ticks == 0 || !seen.insert(pid) {
            return None;
        }
        roots.push(ApplicationProcessRoleRoot {
            role,
            pid,
            start_ticks,
        });
    }
    Some(roots)
}

pub const APPLICATION_PERFORMANCE_PROTOCOL_VERSION: u32 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    fn root(index: usize) -> ApplicationProcessRoleRoot {
        ApplicationProcessRoleRoot {
            role: ApplicationProcessRole::Provider,
            pid: u32::try_from(index + 1).unwrap(),
            start_ticks: u64::try_from(index + 10).unwrap(),
        }
    }

    #[test]
    fn process_role_payload_is_exact_bounded_and_round_trips() {
        let roots = (0..MAX_APPLICATION_PROCESS_ROLE_ROOTS)
            .map(root)
            .collect::<Vec<_>>();
        let encoded = encode_process_role_roots(&roots).expect("encode the declared maximum");
        assert_eq!(
            encoded.len(),
            MAX_APPLICATION_PROCESS_ROLE_ROOTS * APPLICATION_PROCESS_ROLE_ROOT_BYTES
        );
        assert_eq!(decode_process_role_roots(&encoded), Some(roots));

        let oversized = (0..=MAX_APPLICATION_PROCESS_ROLE_ROOTS)
            .map(root)
            .collect::<Vec<_>>();
        assert!(encode_process_role_roots(&oversized).is_none());
        let mut oversized_wire = encoded;
        oversized_wire.extend_from_slice(&[0; APPLICATION_PROCESS_ROLE_ROOT_BYTES]);
        assert!(decode_process_role_roots(&oversized_wire).is_none());
    }

    #[test]
    fn process_role_payload_refuses_unknown_roles_and_ambiguous_identities() {
        let one = root(0);
        let mut unknown = encode_process_role_roots(&[one]).unwrap();
        unknown[0..4].copy_from_slice(&99_u32.to_le_bytes());
        assert!(decode_process_role_roots(&unknown).is_none());

        let duplicate = [
            one,
            ApplicationProcessRoleRoot {
                role: ApplicationProcessRole::DiagnosticGate,
                start_ticks: one.start_ticks + 1,
                ..one
            },
        ];
        assert!(encode_process_role_roots(&duplicate).is_none());
        assert!(decode_process_role_roots(&[0; 15]).is_none());
    }
}
