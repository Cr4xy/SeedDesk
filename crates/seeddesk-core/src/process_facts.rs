//! Bounded, read-only facts about selected processes of one session user.
//! A reference fences PID reuse; no operation signals or activates a process.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub const MAX_REFERENCES: usize = 64;
const MAX_FILE: usize = 64 * 1024;
const MAX_REPLY: usize = 180 * 1024;
const CONTROL_VERSION: u32 = 7;
const PROCESS_INSPECTION: crate::clock::Watchdog =
    crate::clock::Watchdog::named("process_facts.proc_inspection");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessReference {
    pub pid: u32,
    pub start_ticks: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutableIdentity {
    pub device: u64,
    pub inode: u64,
    pub path: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEnvironment {
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub bus_address: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProcessObservation {
    Gone,
    Unavailable,
    Present {
        executable: Option<ExecutableIdentity>,
        arguments: Option<Vec<String>>,
        session: Option<SessionEnvironment>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessFacts {
    pub reference: ProcessReference,
    pub observation: ProcessObservation,
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular process record"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE {
        return Err(io::Error::other("process record exceeds its bound"));
    }
    Ok(bytes)
}
pub fn belongs_to_user(path: &Path, uid: u32) -> io::Result<bool> {
    // Non-dumpable users' proc files can be owned by root. The kernel's UID
    // fields, not that filesystem ownership, decide whose process this is.
    let status = read(&path.join("status"))?;
    let line = status
        .split(|b| *b == b'\n')
        .find_map(|line| line.strip_prefix(b"Uid:"))
        .ok_or_else(|| io::Error::other("missing process credentials"))?;
    let values = std::str::from_utf8(line)
        .ok()
        .and_then(|line| {
            line.split_whitespace()
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()
        })
        .filter(|v| v.len() == 4)
        .ok_or_else(|| io::Error::other("invalid process credentials"))?;
    Ok(values[0] == uid || values[1] == uid)
}
pub fn reference(path: &Path, pid: u32) -> io::Result<Option<ProcessReference>> {
    let stat = read(&path.join("stat"))?;
    let text = std::str::from_utf8(&stat).map_err(io::Error::other)?;
    let (_, tail) = text
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("invalid process stat"))?;
    let fields = tail.split_whitespace().collect::<Vec<_>>();
    if fields.first().is_some_and(|s| matches!(*s, "Z" | "X")) {
        return Ok(None);
    }
    let start_ticks = fields
        .get(19)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other("missing process start time"))?;
    Ok(Some(ProcessReference { pid, start_ticks }))
}
fn environment(path: &Path) -> io::Result<SessionEnvironment> {
    let bytes = read(path)?;
    let value = |prefix: &[u8]| -> io::Result<Option<String>> {
        bytes
            .split(|b| *b == 0)
            .find_map(|s| s.strip_prefix(prefix))
            .map(|s| {
                if s.len() > 2048 {
                    return Err(io::Error::other("session address exceeds its bound"));
                }
                String::from_utf8(s.to_vec()).map_err(io::Error::other)
            })
            .transpose()
    };
    Ok(SessionEnvironment {
        display: value(b"DISPLAY=")?,
        wayland_display: value(b"WAYLAND_DISPLAY=")?,
        bus_address: value(b"DBUS_SESSION_BUS_ADDRESS=")?,
    })
}
fn executable(path: &Path) -> Option<ExecutableIdentity> {
    let m = fs::metadata(path).ok()?;
    let target = fs::read_link(path).ok()?;
    let target = target.to_str().filter(|s| s.len() <= 4096)?;
    Some(ExecutableIdentity {
        device: m.dev(),
        inode: m.ino(),
        path: target.to_owned(),
    })
}
fn arguments(path: &Path) -> Option<Vec<String>> {
    let bytes = read(path).ok()?;
    if bytes.len() > 8192 {
        return None;
    }
    let args = bytes
        .strip_suffix(&[0])
        .unwrap_or(&bytes)
        .split(|b| *b == 0)
        .map(|s| String::from_utf8(s.to_vec()))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    (args.len() <= 256 && args.first().is_some_and(|s| !s.is_empty())).then_some(args)
}
pub fn inspect(proc_root: &Path, uid: u32, wanted: ProcessReference) -> ProcessObservation {
    use ProcessObservation::*;
    if wanted.pid == 0 {
        return Unavailable;
    }
    let path = proc_root.join(wanted.pid.to_string());
    let before = reference(&path, wanted.pid);
    match before {
        Ok(None) => return Gone,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && matches!(fs::metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
        {
            return Gone
        }
        Ok(Some(actual)) if actual != wanted => return Gone,
        Ok(_) => {}
        Err(_) => return Unavailable,
    }
    if !belongs_to_user(&path, uid).unwrap_or(false) {
        return Unavailable;
    }
    let exe = executable(&path.join("exe"));
    let args = arguments(&path.join("cmdline"));
    // Only these session addresses cross the broker boundary. The rest of a
    // protected process's environment is never returned to its user.
    let session = environment(&path.join("environ")).ok();
    match reference(&path, wanted.pid) {
        Ok(None) => return Gone,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && matches!(fs::metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
        {
            return Gone
        }
        Ok(Some(actual)) if actual != wanted => return Gone,
        Ok(_) => {}
        Err(_) => return Unavailable,
    }
    if !belongs_to_user(&path, uid).unwrap_or(false) || executable(&path.join("exe")) != exe {
        return Unavailable;
    }
    Present {
        executable: exe,
        arguments: args,
        session,
    }
}
pub fn collect(
    proc_root: &Path,
    uid: u32,
    references: &[ProcessReference],
) -> io::Result<Vec<ProcessFacts>> {
    if references.len() > MAX_REFERENCES
        || references.iter().any(|r| r.pid == 0 || r.start_ticks == 0)
    {
        return Err(io::Error::other("invalid process reference list"));
    }
    // A process in uninterruptible sleep can hold its /proc files; this bounds
    // how long one answer waits on them.
    let deadline = PROCESS_INSPECTION.deadline(std::time::Duration::from_secs(2));
    let mut bytes = 0;
    Ok(references
        .iter()
        .map(|reference| {
            let mut facts = ProcessFacts {
                reference: *reference,
                observation: if !PROCESS_INSPECTION.expired(deadline) {
                    inspect(proc_root, uid, *reference)
                } else {
                    ProcessObservation::Unavailable
                },
            };
            let size = serde_json::to_vec(&facts).map_or(MAX_REPLY, |b| b.len());
            if bytes + size > MAX_REPLY {
                facts.observation = ProcessObservation::Unavailable;
            } else {
                bytes += size;
            }
            facts
        })
        .collect())
}

pub fn request(socket: &Path, references: &[ProcessReference]) -> io::Result<Vec<ProcessFacts>> {
    use std::{io::Write, net::Shutdown, time::Duration};
    if !socket.is_absolute() || references.len() > MAX_REFERENCES {
        return Err(io::Error::other("invalid process-facts request"));
    }
    let mut stream = crate::unix_socket::connect_with_timeout(socket, Duration::from_secs(3))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let body = serde_json::to_vec(
        &serde_json::json!({"version":CONTROL_VERSION,"command":"process_facts","processes":references}),
    )
    .map_err(io::Error::other)?;
    stream.write_all(&body)?;
    stream.shutdown(Shutdown::Write)?;
    let mut answer = Vec::new();
    stream.take(256 * 1024 + 1).read_to_end(&mut answer)?;
    if answer.len() > 256 * 1024 {
        return Err(io::Error::other("process-facts reply exceeds its bound"));
    }
    let answer: serde_json::Value = serde_json::from_slice(&answer).map_err(io::Error::other)?;
    if answer["version"] != CONTROL_VERSION || answer["status"] != "process_facts" {
        return Err(io::Error::other("process facts are unavailable"));
    }
    let facts: Vec<ProcessFacts> =
        serde_json::from_value(answer["processes"].clone()).map_err(io::Error::other)?;
    if facts.len() != references.len()
        || facts.iter().zip(references).any(|(f, r)| f.reference != *r)
    {
        return Err(io::Error::other(
            "process-facts reply does not match the request",
        ));
    }
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn facts_check_kernel_user_identity_pid_lifetime_and_environment_allowlist() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("41");
        fs::create_dir(&path).unwrap();
        seeddesk_atomic_file::write(path.join("status"), "Uid:\t1234\t1234\t1234\t1234\n").unwrap();
        let mut fields = vec!["0"; 20];
        fields[0] = "S";
        fields[19] = "99";
        seeddesk_atomic_file::write(
            path.join("stat"),
            format!("41 (fixture) {}", fields.join(" ")),
        )
        .unwrap();
        std::os::unix::fs::symlink("/bin/true", path.join("exe")).unwrap();
        seeddesk_atomic_file::write(path.join("cmdline"), b"/bin/true\0profile\0\0").unwrap();
        seeddesk_atomic_file::write(
            path.join("environ"),
            b"SECRET=never-return\0DISPLAY=:77\0DBUS_SESSION_BUS_ADDRESS=unix:path=/fixture\0",
        )
        .unwrap();
        let reference = ProcessReference {
            pid: 41,
            start_ticks: 99,
        };
        let facts = collect(root.path(), 1234, &[reference]).unwrap();
        let encoded = serde_json::to_string(&facts).unwrap();
        assert!(encoded.contains(":77"));
        assert!(!encoded.contains("SECRET"));
        assert!(!encoded.contains("never-return"));
        assert!(
            matches!(&facts[0].observation, ProcessObservation::Present { arguments: Some(args), .. } if args.len() == 3 && args[2].is_empty())
        );
        assert_eq!(
            inspect(root.path(), 1235, reference),
            ProcessObservation::Unavailable
        );
        assert_eq!(
            inspect(
                root.path(),
                1234,
                ProcessReference {
                    start_ticks: 98,
                    ..reference
                }
            ),
            ProcessObservation::Gone
        );
        fs::remove_file(path.join("stat")).unwrap();
        assert_eq!(
            inspect(root.path(), 1234, reference),
            ProcessObservation::Unavailable
        );
        fs::remove_dir_all(&path).unwrap();
        assert_eq!(
            inspect(root.path(), 1234, reference),
            ProcessObservation::Gone
        );
        assert!(collect(root.path(), 1234, &vec![reference; MAX_REFERENCES + 1]).is_err());
    }
}
