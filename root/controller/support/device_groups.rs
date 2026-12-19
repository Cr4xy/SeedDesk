//! The record of the audio/render group additions SeedDesk made, which the
//! uninstaller reads to undo them. It is separate from install-record v1.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(crate) const RECORD: &str = crate::locations::DEVICE_GROUPS_RECORD_PATH;
pub(crate) const GPASSWD: &str = "/usr/bin/gpasswd";
pub(crate) const GETENT: &str = "/usr/bin/getent";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub user: String,
    pub uid: u32,
    pub group: String,
    pub gid: u32,
    pub state: State,
    pub boot_id: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    Pending,
    Complete,
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub version: u32,
    pub entries: Vec<Entry>,
}
impl Record {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= 65536, "device-group record is too large");
        let record: Self = serde_json::from_slice(bytes)
            .context("read device-group provenance; keep it for review")?;
        ensure!(
            record.version == 1,
            "unsupported device-group record version; keep it for review"
        );
        let mut keys = BTreeSet::new();
        for entry in &record.entries {
            ensure!(
                entry.uid != 0
                    && entry.gid != 0
                    && !entry.boot_id.is_empty()
                    && crate::identity::supported_name(&entry.user)
                    && matches!(entry.group.as_str(), "audio" | "render"),
                "invalid device-group provenance; keep it for review"
            );
            ensure!(
                keys.insert((&entry.user, entry.uid, &entry.group, entry.gid)),
                "duplicate device-group provenance"
            );
        }
        Ok(record)
    }
}

pub(crate) fn read_record(root: &Path, owner: fn(u32) -> bool) -> Result<Option<Record>> {
    let path = root.join(RECORD.trim_start_matches('/'));
    let parent = Path::new(RECORD)
        .parent()
        .context("device-group record has no parent")?
        .to_str()
        .context("invalid record parent")?;
    if !crate::footprint::check_directory(root, parent, owner, false)? {
        return Ok(None);
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read sound/render membership record"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && owner(metadata.uid())
            && metadata.mode() & 0o077 == 0
            && metadata.len() <= 65536,
        "device-group record is not a private root-owned regular file; keep it for review"
    );
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    Record::parse(&bytes).map(Some)
}

pub(crate) fn write_record(root: &Path, record: &Record) -> Result<()> {
    let path = root.join(RECORD.trim_start_matches('/'));
    let bytes = serde_json::to_vec(record)?;
    Record::parse(&bytes)?;
    let mut staged = seeddesk_root_atomic_file::Replacing::create(&path)?;
    staged
        .file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    staged.write_all(&bytes)?;
    staged.file().sync_all()?;
    staged.commit()?;
    fs::File::open(path.parent().context("record has no parent")?)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_or_unknown_provenance_never_becomes_a_completed_addition() {
        let record = br#"{"version":1,"entries":[{"user":"fixture","uid":1000,"group":"audio","gid":29,"state":"pending","boot_id":"fixture-boot"}]}"#;
        assert_eq!(
            Record::parse(record).unwrap().entries[0].state,
            State::Pending
        );
        assert!(Record::parse(
            String::from_utf8_lossy(record)
                .replace("pending", "created")
                .as_bytes()
        )
        .is_err());
    }
}
