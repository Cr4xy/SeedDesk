//! The repository's Mutator settings file, and the fixed number of VM
//! forwarding-port ranges.
//!
//! Acceptance guests and human-granted Mutator labs each hold one byte of the
//! shared `vm-acceptance.lock` while they run. That byte is only their claim on
//! one range of host forwarding ports. The Test Worker Pool decides when an
//! acceptance guest starts; a person's own
//! lab starts as soon as it holds a byte, and nothing here limits how many run
//! beyond the number of ranges. The Mutator's settings
//! file lives beside that lock and is read here once for every setting it
//! holds.

use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;

pub const MUTATOR_SETTINGS_FILE_NAME: &str = "mutator-settings.json";
pub const MAX_MUTATOR_SETTINGS_BYTES: u64 = 64 * 1024;
/// The one settings document version this repository writes and reads.
/// Declared beside the file it versions so that the Mutator, the merge
/// manager, and the Test Worker Pool's readers agree on it by construction.
pub const MUTATOR_SETTINGS_SCHEMA: u32 = 1;
/// Must match VM_SLOT_MAXIMUM in tests/vm/vm_acceptance/configuration.py (both lock bytes of
/// vm-acceptance.lock).
pub const MAX_VM_SLOT_COUNT: usize = 64;

/// Opens `path` without following links or blocking, checks that it is a
/// regular file owned by this effective user and within `max_bytes`, and
/// returns its bytes. Returns `Ok(None)` when `path` does not exist.
pub(crate) fn read_owned_regular_file(
    path: &Path,
    label: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("open {label} {}", path.display()))
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label} {}", path.display()))?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "{label} {} must be a regular file owned by this user",
            path.display()
        );
    }
    if metadata.len() > max_bytes {
        bail!(
            "{label} {} is larger than {max_bytes} bytes",
            path.display()
        );
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {label} {}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        bail!(
            "{label} {} grew beyond {max_bytes} bytes while being read",
            path.display()
        );
    }
    Ok(Some(bytes))
}

/// Read the repository's Mutator settings file, if it has one.
///
/// The file is the durable repository-local choice behind several settings —
/// the Test Worker Pool's CPU target (`gate_slots` in
/// `crates/seeddesk-workflow`), the providers, the merge manager's storage
/// limits — so its bounded, ownership-checked read lives here once and each
/// reader deserializes only the fields it owns.
/// A field a reader does not name is read past, which is how a file that
/// still names a setting this repository retired keeps loading. The path is
/// returned with the document so a rejection can name the exact file a person
/// has to repair.
pub fn read_mutator_settings<T: DeserializeOwned>(
    shared_state_directory: &Path,
) -> Result<Option<(PathBuf, T)>> {
    let path = shared_state_directory.join(MUTATOR_SETTINGS_FILE_NAME);
    let Some(bytes) =
        read_owned_regular_file(&path, "Mutator settings", MAX_MUTATOR_SETTINGS_BYTES)?
    else {
        return Ok(None);
    };
    let settings: T = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Mutator settings {}", path.display()))?;
    Ok(Some((path, settings)))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Schema {
        schema: u32,
    }

    #[test]
    fn the_settings_file_is_optional_bounded_and_owned() {
        let temporary = tempfile::tempdir().unwrap();
        assert!(read_mutator_settings::<Schema>(temporary.path())
            .unwrap()
            .is_none());

        // A file written while gate and VM capacities were still settings
        // keeps loading: every reader names only the fields it owns.
        let path = temporary.path().join(MUTATOR_SETTINGS_FILE_NAME);
        seeddesk_atomic_file::write(
            &path,
            br#"{"schema":1,"read_only_mounts":[],"gate_slot_count":5,"vm_slot_count":12}"#,
        )
        .unwrap();
        let (read, settings) = read_mutator_settings::<Schema>(temporary.path())
            .unwrap()
            .unwrap();
        assert_eq!(read, path);
        assert_eq!(settings, Schema { schema: 1 });

        seeddesk_atomic_file::write(&path, vec![b'x'; MAX_MUTATOR_SETTINGS_BYTES as usize + 1])
            .unwrap();
        assert!(format!(
            "{:#}",
            read_mutator_settings::<Schema>(temporary.path()).unwrap_err()
        )
        .contains("is larger than"));

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(format!(
            "{:#}",
            read_mutator_settings::<Schema>(temporary.path()).unwrap_err()
        )
        .contains("regular file owned by this user"));
    }
}
