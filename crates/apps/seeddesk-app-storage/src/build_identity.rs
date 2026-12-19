//! Post-link `scripts/build_identity.py stamp` patches two ELF-section slots (separate section per
//! slot for legacy reader compatibility; layout must match stamper and
//! `tests/vm/test_build_identity.py`). `build_id` names the app repo (`--seeddesk-build-id`);
//! `shared_build_id` names the SeedDesk commit of shared crates for asset-repo apps ("Point
//! at...").

use std::sync::atomic::{AtomicU8, Ordering};

pub const BUILD_ID_ENVIRONMENT: &str = "SEEDDESK_BUILD_ID";
pub const SHARED_BUILD_ID_ENVIRONMENT: &str = "SEEDDESK_SHARED_BUILD_ID";
pub const UNIDENTIFIED_BUILD_ID: &str = "unidentified-build";
pub const MAX_BUILD_ID_BYTES: usize = 128;
pub const BUILD_ID_SLOT_MARKER_BYTES: usize = 32;
pub const BUILD_ID_SLOT_BYTES: usize = BUILD_ID_SLOT_MARKER_BYTES + MAX_BUILD_ID_BYTES;

/// What every slot begins with, by which `scripts/build_identity.py` tells a
/// slot from anything else in its section.
const BUILD_ID_SLOT_MARKER: &[u8] = b"SEEDDESK_BUILD_ID_SLOT_V1";
/// What the shared build identity's slot begins with: a marker of its own,
/// so neither slot can ever be mistaken for the other.
const SHARED_BUILD_ID_SLOT_MARKER: &[u8] = b"SEEDDESK_SHARED_BUILD_ID_V1";

/// This executable's slot: the marker and an empty field, until the app's
/// Makefile stamps the identity into the finished file. The identity is not
/// compiled in, so a commit that changes no source of an app rebuilds none
/// of it, and a copy of the executable carries its identity wherever it
/// goes. The section keeps the slot apart from every other constant. Its bytes are atomics: the program never
/// writes them, but a load from mutable data is never folded into the
/// initial value the compiler can see in the source, so the executable reads
/// what the file holds. A static placed in a section counts as unsafe code
/// to the lint; nothing here dereferences anything.
#[allow(unsafe_code)]
#[used]
#[link_section = ".seeddesk_build_id"]
static BUILD_ID_SLOT: [AtomicU8; BUILD_ID_SLOT_BYTES] = unstamped_slot(BUILD_ID_SLOT_MARKER);

/// The shared build identity's slot, exactly like [`BUILD_ID_SLOT`] but in
/// a section of its own, which no reader of the build identity looks in.
#[allow(unsafe_code)]
#[used]
#[link_section = ".seeddesk_shared_build_id"]
static SHARED_BUILD_ID_SLOT: [AtomicU8; BUILD_ID_SLOT_BYTES] =
    unstamped_slot(SHARED_BUILD_ID_SLOT_MARKER);

const fn unstamped_slot_bytes(marker: &[u8]) -> [u8; BUILD_ID_SLOT_BYTES] {
    let mut slot = [0; BUILD_ID_SLOT_BYTES];
    let mut index = 0;
    while index < marker.len() {
        slot[index] = marker[index];
        index += 1;
    }
    slot
}

const fn unstamped_slot(marker: &[u8]) -> [AtomicU8; BUILD_ID_SLOT_BYTES] {
    let bytes = unstamped_slot_bytes(marker);
    let mut slot = [const { AtomicU8::new(0) }; BUILD_ID_SLOT_BYTES];
    let mut index = 0;
    while index < BUILD_ID_SLOT_BYTES {
        slot[index] = AtomicU8::new(bytes[index]);
        index += 1;
    }
    slot
}

pub fn plausible_build_id(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= MAX_BUILD_ID_BYTES
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub fn identity_in_slot(slot: &[u8; BUILD_ID_SLOT_BYTES]) -> Option<String> {
    let field = &slot[BUILD_ID_SLOT_MARKER_BYTES..];
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    let candidate = std::str::from_utf8(&field[..end]).ok()?;
    plausible_build_id(candidate).then(|| candidate.to_owned())
}

fn identity_in_image(slot: &[AtomicU8; BUILD_ID_SLOT_BYTES]) -> Option<String> {
    let mut bytes = [0; BUILD_ID_SLOT_BYTES];
    for (byte, atomic) in bytes.iter_mut().zip(slot.iter()) {
        *byte = atomic.load(Ordering::Relaxed);
    }
    identity_in_slot(&bytes)
}

pub fn stamped_build_id() -> Option<String> {
    identity_in_image(&BUILD_ID_SLOT)
}

pub fn stamped_shared_build_id() -> Option<String> {
    identity_in_image(&SHARED_BUILD_ID_SLOT)
}

pub fn resolve_build_id(environment: Option<&std::ffi::OsStr>, stamped: Option<&str>) -> String {
    if let Some(value) = environment.and_then(|value| value.to_str()) {
        let value = value.trim();
        if plausible_build_id(value) {
            return value.to_owned();
        }
    }
    if let Some(identity) = stamped.filter(|identity| plausible_build_id(identity)) {
        return identity.to_owned();
    }
    UNIDENTIFIED_BUILD_ID.to_owned()
}

/// Returns the app repo revision (`SEEDDESK_BUILD_ID` from launcher, else Makefile-stamped binary
/// slot, with `-dirty` outside a clean commit).
pub fn build_id() -> &'static str {
    static IDENTITY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    IDENTITY.get_or_init(|| {
        let environment = std::env::var_os(BUILD_ID_ENVIRONMENT);
        let stamped = stamped_build_id();
        resolve_build_id(environment.as_deref(), stamped.as_deref())
    })
}

/// Returns the SeedDesk revision for shared crates (`SEEDDESK_SHARED_BUILD_ID` from launcher, else
/// Makefile-stamped slot, with `-dirty` outside a clean commit) or `UNIDENTIFIED_BUILD_ID`. Never
/// falls back to `build_id`, which for asset-repo apps names a different repository.
pub fn shared_build_id() -> &'static str {
    static IDENTITY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    IDENTITY.get_or_init(|| {
        let environment = std::env::var_os(SHARED_BUILD_ID_ENVIRONMENT);
        let stamped = stamped_shared_build_id();
        resolve_build_id(environment.as_deref(), stamped.as_deref())
    })
}

/// Where SeedDesk's crates stand in its tree. Every crate an app builds on
/// from SeedDesk lies below it, and no app does: SeedDesk's own apps lie
/// below `apps/`, and an asset repository's below `app-repositories/`.
pub const SHARED_CRATES_DIRECTORY: &str = "crates";

/// Returns whether a checkout-relative source `path` lies in a SeedDesk shared crate (attributed to
/// `shared_build_id`) rather than an app (`build_id`). Single rule used by
/// `seeddesk_app_commons::widget_source!` and enforced by the inventory oracle in app tests.
#[must_use]
pub const fn in_shared_crate(path: &str) -> bool {
    let (path, directory) = (path.as_bytes(), SHARED_CRATES_DIRECTORY.as_bytes());
    if path.len() <= directory.len() + 1 || path[directory.len()] != b'/' {
        return false;
    }
    let mut index = 0;
    while index < directory.len() {
        if path[index] != directory[index] {
            return false;
        }
        index += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        identity_in_slot, unstamped_slot_bytes, BUILD_ID_SLOT_MARKER, BUILD_ID_SLOT_MARKER_BYTES,
        SHARED_BUILD_ID_SLOT_MARKER,
    };

    /// Both markers fit the marker's fixed width, and neither is the other or
    /// begins it, so no reader of one slot can take the other for its own.
    #[test]
    fn the_two_slots_are_told_apart_by_their_markers() {
        for marker in [BUILD_ID_SLOT_MARKER, SHARED_BUILD_ID_SLOT_MARKER] {
            assert!(marker.len() <= BUILD_ID_SLOT_MARKER_BYTES);
        }
        let own = unstamped_slot_bytes(BUILD_ID_SLOT_MARKER);
        let shared = unstamped_slot_bytes(SHARED_BUILD_ID_SLOT_MARKER);
        assert_ne!(
            own[..BUILD_ID_SLOT_MARKER_BYTES],
            shared[..BUILD_ID_SLOT_MARKER_BYTES]
        );
        assert_eq!(identity_in_slot(&own), None);
        assert_eq!(identity_in_slot(&shared), None);
    }

    #[test]
    fn a_stamped_slot_names_its_own_identity() {
        let mut shared = unstamped_slot_bytes(SHARED_BUILD_ID_SLOT_MARKER);
        let identity = b"0123456789abcdef0123456789abcdef01234567-dirty";
        shared[BUILD_ID_SLOT_MARKER_BYTES..BUILD_ID_SLOT_MARKER_BYTES + identity.len()]
            .copy_from_slice(identity);
        assert_eq!(
            identity_in_slot(&shared).as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567-dirty")
        );
    }
}
