//! Host-owned durable sound/render access, separate from install-record v1.
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;

pub(crate) const RECORD: &str = seeddesk::locations::DEVICE_GROUPS_RECORD_PATH;
pub(crate) const GETENT: &str = "/usr/bin/getent";
pub(crate) const ID: &str = "/usr/bin/id";
pub(crate) const PREFLIGHT_POLICY: &str = "durable audio/render groups v1; existing user-manager and login credentials; reboot after additions";
const REPAIR: &str = "Run sudo make run-fast from the SeedDesk checkout, then reboot. A new terminal or restarting PipeWire is insufficient: every login and the account's user services must acquire the new groups.";
const REBOOT: &str = "SeedDesk's sound and render setup is complete and nothing is wrong; it only needs one reboot. Reboot, then run the same command again. Why: SeedDesk needs your account in the audio and render groups, and newly added groups take effect only after a reboot.";

/// The account database already grants the groups; only processes started
/// before the addition, or the boot that added them, stand in the way.
#[derive(Debug)]
struct RebootNeeded;
impl std::fmt::Display for RebootNeeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .write_str("the running login or user services predate the audio/render membership")
    }
}
impl std::error::Error for RebootNeeded {}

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
                    && seeddesk::authentication::identity::supported_name(&entry.user)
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

fn ids(text: &str) -> Result<BTreeSet<u32>> {
    text.split_whitespace()
        .map(|id| id.parse().context("unreadable group identity"))
        .collect()
}

fn required_groups() -> Result<BTreeSet<u32>> {
    let text = crate::process::command_output(
        Command::new(GETENT).args(["group", "audio", "render"]),
        "resolve host audio/render groups",
    ).context("The host needs audio and render groups. Check getent group audio render; create each missing local group with sudo groupadd --system audio or sudo groupadd --system render, then run the host dependency installer and reboot. Directory-managed groups must be repaired in their directory")?;
    let mut groups = BTreeSet::new();
    let mut names = BTreeSet::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split(':').collect();
        ensure!(
            fields.len() == 4 && matches!(fields[0], "audio" | "render"),
            "unreadable audio/render group"
        );
        names.insert(fields[0]);
        groups.insert(fields[2].parse().context("invalid audio/render group ID")?);
    }
    ensure!(
        names == BTreeSet::from(["audio", "render"]),
        "The host needs audio and render groups. Create the missing group with sudo groupadd --system audio or sudo groupadd --system render, then run the host dependency installer and reboot"
    );
    Ok(groups)
}

pub(crate) fn check_process_status(text: &str, uid: u32, required: &BTreeSet<u32>) -> Result<()> {
    let values = |name: &str| -> Result<Vec<u32>> {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .context("process credentials are unavailable")?
            .split_whitespace()
            .map(|id| id.parse().context("unreadable process identity"))
            .collect()
    };
    let users = values("Uid:")?;
    ensure!(
        users.len() == 4 && users.iter().all(|value| *value == uid),
        "the user process changed account"
    );
    let group_ids = values("Gid:")?;
    ensure!(
        group_ids.len() == 4,
        "process group credentials are unavailable"
    );
    // Linux file access checks fsgid (column 4), not real/saved GID.
    let mut groups: BTreeSet<_> = values("Groups:")?.into_iter().collect();
    groups.insert(group_ids[3]);
    if !required.is_subset(&groups) {
        return Err(RebootNeeded.into());
    }
    Ok(())
}

/// Inspect live user manager instead of a runuser probe, whose initgroups hides stale PipeWire.
pub(crate) fn verify(uid: u32, session_leader: Option<u32>) -> Result<()> {
    verify_inner(uid, session_leader).map_err(explain)
}
fn explain(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<RebootNeeded>().is_some() {
        return anyhow!(REBOOT);
    }
    error.context(format!(
        "SeedDesk needs lasting sound and render access for the desktop account. {REPAIR}"
    ))
}
fn verify_inner(uid: u32, session_leader: Option<u32>) -> Result<()> {
    let account = seeddesk::authentication::identity::by_uid(uid)?;
    let required = required_groups()?;
    let groups = crate::process::command_output(
        Command::new(ID).args(["-G", "--", &account.user]),
        "check desktop account groups",
    )?;
    ensure!(
        required.is_subset(&ids(&groups)?),
        "the desktop account lacks audio/render membership. For an account managed outside /etc/passwd or groups managed outside /etc/group, add that membership in the directory that provides them, verify with id -G, then reboot"
    );
    if let Some(record) = readable_record_for_hint(unsafe { libc::geteuid() }, || {
        read_record(Path::new("/"), seeddesk::owner_is_immutable_root)
    }) {
        let boot_id =
            fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_else(|error| {
                eprintln!(
                    "SeedDesk warning: the sound/render reboot hint could not be checked: {error}"
                );
                String::new()
            });
        if record.entries.iter().any(|entry| {
            entry.uid == uid && entry.user == account.user && entry.boot_id == boot_id.trim()
        }) {
            return Err(RebootNeeded.into());
        }
    }
    let unit = format!("user@{uid}.service");
    let pid = crate::process::command_output(
        Command::new(seeddesk::SYSTEMCTL_PATH).args([
            "show",
            "--property=MainPID",
            "--value",
            "--",
            &unit,
        ]),
        "inspect the desktop account's running user services",
    )?;
    let pid: u32 = pid
        .trim()
        .parse()
        .context("the desktop account's user services have no process")?;
    ensure!(
        pid > 1,
        "the desktop account's user services are not running"
    );
    check_process_status(
        &fs::read_to_string(format!("/proc/{pid}/status"))?,
        uid,
        &required,
    )?;
    if let Some(pid) = session_leader {
        let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
        check_login_status(pid, status, uid, &required)?;
    }
    Ok(())
}

/// The record is root-only, so an account launch never tries to read it and
/// relies on the live credential checks alone.
fn readable_record_for_hint(
    euid: u32,
    read: impl FnOnce() -> Result<Option<Record>>,
) -> Option<Record> {
    if euid != 0 {
        return None;
    }
    record_for_hint(read())
}
fn record_for_hint(record: Result<Option<Record>>) -> Option<Record> {
    record.unwrap_or_else(|error| {
        eprintln!("SeedDesk warning: sound/render provenance could not be read: {error:#}. The reboot hint was skipped; live credentials are still checked. Keep the record for review before uninstalling.");
        None
    })
}

// Walk root PAM worker ancestry from logind leader to the user's login process; ignore fresh
// initgroups.
fn check_login_status(pid: u32, status: String, uid: u32, required: &BTreeSet<u32>) -> Result<()> {
    let mut pending = vec![(pid, status)];
    let mut visited = BTreeSet::new();
    while let Some((pid, status)) = pending.pop() {
        ensure!(
            visited.insert(pid) && visited.len() <= 4096,
            "unbounded login process ancestry"
        );
        let users = ids(status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .context("login credentials unavailable")?)?;
        if users == BTreeSet::from([uid]) {
            return check_process_status(&status, uid, required);
        }
        if users == BTreeSet::from([0]) {
            for child in
                fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))?.split_whitespace()
            {
                let child: u32 = child.parse()?;
                pending.push((child, fs::read_to_string(format!("/proc/{child}/status"))?));
            }
        }
    }
    bail!("the running login has no verifiable desktop-account process")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_provenance_skips_only_the_reboot_hint() {
        assert!(record_for_hint(Err(anyhow::anyhow!("damaged record"))).is_none());
        assert!(record_for_hint(Ok(None)).is_none());
        let record = Record {
            version: 1,
            entries: Vec::new(),
        };
        assert!(record_for_hint(Ok(Some(record))).is_some());
        assert!(check_process_status(
            "Uid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\nGroups:\t29\n",
            1000,
            &BTreeSet::from([29, 107])
        )
        .is_err());
    }
    #[test]
    fn only_root_reads_the_root_only_provenance_record() {
        let record = || {
            Ok(Some(Record {
                version: 1,
                entries: Vec::new(),
            }))
        };
        assert!(
            readable_record_for_hint(1000, || -> Result<Option<Record>> {
                panic!("an account read the root-only record")
            })
            .is_none()
        );
        assert!(readable_record_for_hint(0, record).is_some());
    }
    #[test]
    fn database_membership_cannot_replace_live_credentials() {
        let groups = BTreeSet::from([29, 107]);
        assert!(check_process_status(
            "Uid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\nGroups:\t29 107\n",
            1000,
            &groups
        )
        .is_ok());
        assert!(check_process_status(
            "Uid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\nGroups:\t29\n",
            1000,
            &groups
        )
        .is_err());
        assert!(check_process_status(
            "Uid:\t0 0 0 0\nGid:\t1000 1000 1000 1000\nGroups:\t29 107\n",
            1000,
            &groups
        )
        .is_err());
        assert!(check_process_status(
            "Uid:\t1000 1000 1000 1000\nGid:\t29 29 29 29\nGroups:\t107\n",
            1000,
            &groups
        )
        .is_ok());
    }
    #[test]
    fn only_stale_credentials_ask_for_just_a_reboot() {
        let stale = check_process_status(
            "Uid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\nGroups:\t29\n",
            1000,
            &BTreeSet::from([29, 107]),
        )
        .unwrap_err();
        assert_eq!(explain(stale).to_string(), REBOOT);
        let changed = check_process_status(
            "Uid:\t0 0 0 0\nGid:\t1000 1000 1000 1000\nGroups:\t29 107\n",
            1000,
            &BTreeSet::from([29, 107]),
        )
        .unwrap_err();
        assert!(format!("{:#}", explain(changed)).contains(REPAIR));
        assert!(format!(
            "{:#}",
            explain(anyhow!("the desktop account lacks audio/render membership"))
        )
        .contains(REPAIR));
    }
    #[test]
    fn saved_group_is_not_file_access_authority() {
        assert!(check_process_status(
            "Uid:\t1000 1000 1000 1000\nGid:\t29 1000 29 1000\nGroups:\t107\n",
            1000,
            &BTreeSet::from([29, 107])
        )
        .is_err());
    }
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
