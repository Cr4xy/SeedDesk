//! Process birth identity used by account supervision completion records,
//! plus cgroup retirement helpers retained for unit-test coverage.

#[cfg(test)]
use anyhow::{bail, Context};
use anyhow::{ensure, Result};
#[cfg(test)]
use serde::Serialize;
#[cfg(test)]
use std::collections::BTreeMap;
#[cfg(test)]
use std::ffi::CString;
#[cfg(test)]
use std::fs;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
#[cfg(test)]
use std::io::{Seek, Write};
#[cfg(test)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(test)]
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
#[cfg(test)]
use std::path::Component;
use std::path::Path;

#[cfg(test)]
const MAX_RECORD: u64 = 4096;

#[cfg(test)]
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct InstalledIdentity {
    pub boot: String,
    pub invocation: String,
    pub run: String,
    pub pid: i32,
    pub started: u64,
    pub start_ticks: u64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Population {
    Populated,
    Empty,
    Removed,
}

#[cfg(test)]
#[derive(Serialize)]
pub(crate) struct RetirementReceipt {
    pub schema: u32,
    pub receipt: String,
    pub installed: InstalledIdentity,
    pub service_group: [u64; 2],
    pub service_events: [u64; 2],
    pub group: [u64; 2],
    pub events: [u64; 2],
    pub creator_reaped: bool,
    pub service_state: Population,
    pub scope_state: Population,
}

#[cfg(test)]
pub(crate) struct PinnedGroup {
    directory: File,
    events: File,
}

#[cfg(test)]
fn identity(file: &File) -> io::Result<[u64; 2]> {
    let metadata = file.metadata()?;
    Ok([metadata.dev(), metadata.ino()])
}

fn read_bounded(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "retirement observation exceeded its bound"
    );
    Ok(bytes)
}

fn open_readonly(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
}

#[cfg(test)]
fn open_at(directory: &File, name: &str, is_directory: bool) -> Result<File> {
    let name = CString::new(name)?;
    let flags = libc::O_RDONLY
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK
        | if is_directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: the directory is retained and name is one checked component.
    let descriptor = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error()).context("open original retirement group");
    }
    // SAFETY: openat returned one new descriptor, owned here exactly once.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(test)]
impl PinnedGroup {
    pub(crate) fn pin(root: &File, relative: &Path) -> Result<Self> {
        ensure!(
            relative.components().count() > 0,
            "retirement group is empty"
        );
        let mut directory = root.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                bail!("retirement group is not a canonical relative path");
            };
            directory = open_at(
                &directory,
                name.to_str().context("group component is not text")?,
                true,
            )?;
        }
        let events = open_at(&directory, "cgroup.events", false)?;
        Ok(Self { directory, events })
    }

    pub(crate) fn population(&mut self) -> Result<Population> {
        let read = self
            .events
            .rewind()
            .map_err(anyhow::Error::from)
            .and_then(|()| read_bounded(&mut self.events, MAX_RECORD));
        population_read(read)
    }

    pub(crate) fn identities(&self) -> Result<([u64; 2], [u64; 2])> {
        Ok((identity(&self.directory)?, identity(&self.events)?))
    }
}

#[cfg(test)]
pub(crate) fn population_read(read: Result<Vec<u8>>) -> Result<Population> {
    let bytes = match read {
        Ok(bytes) => bytes,
        // kernfs returns ENODEV on a pinned cgroup.events fd once the cgroup is removed.
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.raw_os_error() == Some(libc::ENODEV)) =>
        {
            return Ok(Population::Removed);
        }
        Err(error) => return Err(error),
    };
    let text = std::str::from_utf8(&bytes)?;
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        let pair: Vec<_> = line.split_whitespace().collect();
        ensure!(
            pair.len() == 2 && fields.insert(pair[0], pair[1]).is_none(),
            "malformed cgroup events"
        );
    }
    match fields.get("populated") {
        Some(&"0") => Ok(Population::Empty),
        Some(&"1") => Ok(Population::Populated),
        _ => bail!("original group population is unavailable"),
    }
}

pub(crate) fn process_birth(pid: i32) -> Result<Option<u64>> {
    let read = open_readonly(Path::new(&format!("/proc/{pid}/stat")))
        .map_err(anyhow::Error::from)
        .and_then(|file| read_bounded(file, 8192));
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH))) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    let stat = std::str::from_utf8(&bytes)?;
    let parsed = seeddesk::launcher::parse_proc_stat(pid, stat).map_err(anyhow::Error::msg)?;
    // An original zombie is still present. Only disappearance or a changed
    // birth closes this read-only obligation; no signal authority is added.
    Ok(Some(parsed.start_time))
}

#[cfg(test)]
pub(crate) fn await_drained(
    mut creator_reaped: impl FnMut() -> Result<bool>,
    mut service: impl FnMut() -> Result<Population>,
    mut login: impl FnMut() -> Result<Population>,
    mut guard: impl FnMut() -> Result<()>,
    mut pause: impl FnMut(),
) -> Result<(Population, Population)> {
    loop {
        guard()?;
        if creator_reaped()? {
            let service_state = service()?;
            if service_state != Population::Populated {
                let login_state = login()?;
                if login_state != Population::Populated {
                    return Ok((service_state, login_state));
                }
            }
        }
        pause();
    }
}

#[cfg(test)]
pub(crate) fn publish(receipt: &RetirementReceipt, path: &Path) -> Result<()> {
    let parent = path.parent().context("retirement record has no parent")?;
    let metadata = fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "retirement record parent is not protected"
    );
    let bytes = serde_json::to_vec(receipt)?;
    ensure!(
        bytes.len() as u64 <= MAX_RECORD,
        "retirement receipt exceeded its bound"
    );
    let mut temporary = tempfile::Builder::new()
        .prefix(".seeddesk-retirement-")
        .tempfile_in(parent)?;
    temporary.write_all(&bytes)?;
    temporary
        .persist(path)
        .map_err(|error| error.error)
        .context("publish original session retirement")?;
    Ok(())
}
