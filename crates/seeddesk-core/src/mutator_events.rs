//! Read-only attention subscriptions for local applications.
//!
//! A connected reader receives the current snapshot followed by replacements.
//! Disconnecting retires that source's state; reconnecting starts with a fresh
//! snapshot. Notifications confer no authority to answer a question or card.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::fd::{AsFd, BorrowedFd},
    os::unix::{
        fs::DirBuilderExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub const SCHEMA: u32 = 1;
/// A launch declaration, not authority: integrations can defer startup on an
/// older session until the installed runtime is restarted.
pub const CAPABILITY_ENV: &str = "SEEDDESK_ATTENTION_SUBSCRIPTIONS";
pub fn available_in_session() -> bool {
    std::env::var_os(CAPABILITY_ENV).as_deref() == Some(std::ffi::OsStr::new("1"))
}
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024;

/// Counts use Mutator's ordinary attention exclusions and coordinator rules.
/// `eligible` includes work which can progress without the person. A nonzero
/// `waiting == eligible` means all eligible conversations need the person.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema: u32,
    pub waiting: usize,
    pub eligible: usize,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            waiting: 0,
            eligible: 0,
        }
    }
}

/// One source's current state and optional location for integrations which
/// explicitly import that source's existing preferences. No transcript content
/// or approval capabilities are included.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
    snapshot: Snapshot,
    source_state_directory: Option<PathBuf>,
}

pub fn directory(home: &Path) -> PathBuf {
    home.join(".local/state/seeddesk/mutator-events")
}

/// A publisher's caller must hold its source's exclusive ownership lease
/// before binding, including while retiring a stale socket left after a crash.
pub struct Publisher {
    listener: UnixListener,
    path: PathBuf,
    readers: Vec<UnixStream>,
    snapshot: Option<Snapshot>,
    source_state_directory: Option<PathBuf>,
}

impl Publisher {
    pub fn bind(path: PathBuf) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing subscription directory"))?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let listener = crate::unix_socket::bind_fresh(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            readers: Vec::new(),
            snapshot: None,
            source_state_directory: None,
        })
    }

    pub fn bind_for_store(path: PathBuf, source: PathBuf) -> io::Result<Self> {
        let mut publisher = Self::bind(path)?;
        publisher.source_state_directory = Some(source);
        Ok(publisher)
    }

    pub fn listener_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }

    pub fn reader_fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.readers.iter().map(UnixStream::as_fd)
    }

    /// Accept subscriptions and publish only changes. Slow readers are
    /// disconnected and must resubscribe; they cannot block Mutator.
    pub fn reconcile(&mut self, snapshot: Snapshot) -> io::Result<()> {
        self.readers.retain_mut(|reader| {
            let mut byte = [0];
            matches!(reader.read(&mut byte), Err(error) if error.kind() == io::ErrorKind::WouldBlock)
        });
        let mut bytes = serde_json::to_vec(&Publication {
            snapshot,
            source_state_directory: self.source_state_directory.clone(),
        })?;
        bytes.push(b'\n');
        if self.snapshot != Some(snapshot) {
            self.readers
                .retain_mut(|reader| reader.write_all(&bytes).is_ok());
            self.snapshot = Some(snapshot);
        }
        loop {
            match self.listener.accept() {
                Ok((mut reader, _)) => {
                    reader.set_nonblocking(true)?;
                    if reader.write_all(&bytes).is_ok() {
                        self.readers.push(reader);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        crate::socket_end::end_socket(&self.listener);
        for reader in &self.readers {
            let _ = reader.shutdown(Shutdown::Both);
        }
        let _ = fs::remove_file(&self.path);
    }
}

struct Reader {
    stream: UnixStream,
    bytes: Vec<u8>,
    publication: Option<Publication>,
}

impl Reader {
    fn poll(&mut self) -> io::Result<()> {
        let mut chunk = [0; 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => {
                    self.bytes.extend_from_slice(&chunk[..read]);
                    while let Some(end) = self.bytes.iter().position(|byte| *byte == b'\n') {
                        if end > MAX_SNAPSHOT_BYTES {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        let publication: Publication = serde_json::from_slice(&self.bytes[..end])?;
                        let snapshot = publication.snapshot;
                        if snapshot.schema != SCHEMA || snapshot.waiting > snapshot.eligible {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        self.publication = Some(publication);
                        self.bytes.drain(..=end);
                    }
                    if self.bytes.len() > MAX_SNAPSHOT_BYTES {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Follows every Mutator chat store published in one home, without reading
/// transcripts or settings. Call off the UI thread; reconnection is bounded.
pub struct Subscriber {
    directory: PathBuf,
    readers: BTreeMap<PathBuf, Reader>,
}

impl Subscriber {
    pub fn below(home: &Path) -> Self {
        Self {
            directory: directory(home),
            readers: BTreeMap::new(),
        }
    }

    pub fn source_state_directories(&self) -> impl Iterator<Item = &Path> {
        self.readers.values().filter_map(|reader| {
            reader
                .publication
                .as_ref()?
                .source_state_directory
                .as_deref()
        })
    }
    pub fn descriptors(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.readers.values().map(|reader| reader.stream.as_fd())
    }

    pub fn poll(&mut self) -> io::Result<Snapshot> {
        self.readers.retain(|path, _| path.exists());
        match fs::read_dir(&self.directory) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path.extension().is_none_or(|extension| extension != "sock")
                        || self.readers.contains_key(&path)
                    {
                        continue;
                    }
                    if let Ok(stream) =
                        crate::unix_socket::connect_with_timeout(&path, Duration::from_millis(100))
                    {
                        stream.set_nonblocking(true)?;
                        self.readers.insert(
                            path,
                            Reader {
                                stream,
                                bytes: Vec::new(),
                                publication: None,
                            },
                        );
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.readers.retain(|_, reader| reader.poll().is_ok());
        let mut answer = Snapshot::default();
        for reader in self.readers.values() {
            if let Some(publication) = &reader.publication {
                let snapshot = publication.snapshot;
                answer.waiting = answer.waiting.saturating_add(snapshot.waiting);
                answer.eligible = answer.eligible.saturating_add(snapshot.eligible);
            }
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriptions_start_current_follow_changes_and_retire_disconnected_state() {
        let home = tempfile::tempdir().unwrap();
        let path = directory(home.path()).join("source.sock");
        let mut publisher = Publisher::bind(path.clone()).unwrap();
        let mut subscriber = Subscriber::below(home.path());
        let waiting = Snapshot {
            waiting: 2,
            eligible: 3,
            ..Snapshot::default()
        };
        publisher.reconcile(waiting).unwrap();
        assert_eq!(subscriber.poll().unwrap(), Snapshot::default());
        publisher.reconcile(waiting).unwrap();
        assert_eq!(subscriber.poll().unwrap(), waiting);
        publisher.reconcile(Snapshot::default()).unwrap();
        assert_eq!(subscriber.poll().unwrap(), Snapshot::default());
        drop(publisher);
        assert_eq!(subscriber.poll().unwrap(), Snapshot::default());
        let mut restarted = Publisher::bind(path).unwrap();
        subscriber.poll().unwrap();
        restarted.reconcile(waiting).unwrap();
        assert_eq!(subscriber.poll().unwrap(), waiting);
    }
}
