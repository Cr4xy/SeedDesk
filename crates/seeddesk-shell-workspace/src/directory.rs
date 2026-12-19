//! Directory observations retain the last complete list until a matching reply arrives.
use seeddesk_wait::BoundedReader as DesktopReader;
use std::{
    fs, io,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};
pub const MAX_DESKTOP_TILES: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntry {
    /// Raw filesystem byte name: Linux filenames need not be UTF-8, so opening an entry must pass
    /// these exact bytes rather than the lossy display label.
    pub name: Vec<u8>,
    /// The same name as the shell can draw it. Bytes no encoding explains are
    /// replacement characters here and nowhere else: what is drawn may lose
    /// them, what is opened never does.
    pub label: String,
    /// Whether the entry is a directory, following symbolic links exactly as
    /// opening it would. A link to a folder is a folder here.
    pub directory: bool,
}

/// Derived listing held in-process rather than in persisted generation state: reloads re-read the
/// filesystem rather than carrying stale directory snapshots across restarts.
pub struct DesktopDirectory {
    pub path: PathBuf,
    pub entries: Rc<Vec<DesktopEntry>>,
    pub total: usize,
    pub available: Rc<Vec<bool>>,
    pub held: seeddesk_ui::stable_list::StableList<Rc<Vec<DesktopEntry>>>,
    pub unavailable: Option<String>,
    pub epoch: u64,
    pub pending: Option<u64>,
    pub polled: Option<Instant>,
    pub worker: Option<DesktopReader<DesktopRead, DesktopReadResult>>,
}

#[derive(Clone, Copy, Debug)]
pub struct DesktopRead {
    pub epoch: u64,
    pub force: bool,
}
#[derive(Debug)]
pub struct DesktopReadResult {
    pub epoch: u64,
    pub listing: io::Result<Option<Vec<DesktopEntry>>>,
}

impl DesktopDirectory {
    pub fn show(&mut self, entries: Rc<Vec<DesktopEntry>>) {
        self.total = entries.len();
        self.available = Rc::new(vec![true; entries.len().min(MAX_DESKTOP_TILES)]);
        self.entries = entries;
    }

    pub fn accept(&mut self, result: DesktopReadResult) {
        if self.pending == Some(result.epoch) {
            self.pending = None;
        }
        if result.epoch != self.epoch {
            return;
        }
        match result.listing {
            Ok(listing) => {
                if let Some(entries) = listing {
                    let newest: std::collections::HashMap<&[u8], bool> = entries
                        .iter()
                        .map(|entry| (entry.name.as_slice(), entry.directory))
                        .collect();
                    let available = self
                        .entries
                        .iter()
                        .take(MAX_DESKTOP_TILES)
                        .enumerate()
                        .map(|(index, entry)| {
                            self.available.get(index).copied().unwrap_or(true)
                                && newest.get(entry.name.as_slice()) == Some(&entry.directory)
                        })
                        .collect::<Vec<_>>();
                    if available != *self.available {
                        self.available = Rc::new(available);
                    }
                    if let Some(entries) = self.held.offer(Rc::new(entries)) {
                        self.show(entries);
                    }
                }
                self.unavailable = None;
            }
            Err(error) => {
                self.held.discard_pending();
                eprintln!(
                    "desktop_directory_unavailable path={} error={error}",
                    self.path.display()
                );
                self.unavailable = Some(
                    "Desktop folder is unavailable. Showing the last listing; retrying.".into(),
                );
            }
        }
    }
    pub fn poll(&mut self) {
        if let Some(answer) = self.worker.as_ref().and_then(DesktopReader::answer) {
            self.accept(answer);
        }
        let now = seeddesk_core::clock::behaviour();
        if self.pending.is_none()
            && self
                .polled
                .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1))
            && self.worker.as_ref().is_some_and(|worker| {
                worker.request(DesktopRead {
                    epoch: self.epoch,
                    force: self.polled.is_none(),
                })
            })
        {
            self.pending = Some(self.epoch);
            self.polled = Some(now);
        }
    }
}

/// All filesystem work lives on the persistent reader, including creation and
/// the timestamp check. A missing directory is empty; other failures retain
/// the last complete listing and keep trying on the ordinary poll cadence.
#[cfg_attr(test, allow(dead_code))]
pub fn read_desktop_snapshot(
    path: &Path,
    read_at: &mut Option<SystemTime>,
    force: bool,
) -> io::Result<Option<Vec<DesktopEntry>>> {
    let answer = (|| {
        if let Err(error) = fs::create_dir(path) {
            if error.kind() != io::ErrorKind::AlreadyExists
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error);
            }
        }
        let changed_at = fs::metadata(path)?.modified()?;
        if !force && *read_at == Some(changed_at) {
            return Ok(None);
        }
        let (entries, _) = read_desktop_entries(path)?;
        *read_at = Some(changed_at);
        Ok(Some(entries))
    })();
    match answer {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            *read_at = None;
            Ok(Some(Vec::new()))
        }
        Err(error) => {
            *read_at = None;
            Err(error)
        }
        other => other,
    }
}

pub fn read_desktop_entries(path: &Path) -> io::Result<(Vec<DesktopEntry>, usize)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().into_vec();
        if name.first() == Some(&b'.') {
            continue;
        }
        let directory = match fs::metadata(entry.path()) {
            Ok(metadata) => metadata.is_dir(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        entries.push(DesktopEntry {
            label: String::from_utf8_lossy(&name).into_owned(),
            name,
            directory,
        });
    }
    sort_desktop_entries(&mut entries);
    let total = entries.len();
    Ok((entries, total))
}
pub fn sort_desktop_entries(entries: &mut [DesktopEntry]) {
    entries.sort_by(|left, right| {
        right
            .directory
            .cmp(&left.directory)
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_reader_distinguishes_missing_from_unreadable_and_follows_links_off_thread() {
        let home = tempfile::tempdir().unwrap();
        let missing_parent = home.path().join("absent/Desktop");
        assert_eq!(
            read_desktop_snapshot(&missing_parent, &mut None, true).unwrap(),
            Some(vec![])
        );
        let file = home.path().join("file");
        seeddesk_atomic_file::write(&file, b"not a directory").unwrap();
        assert!(read_desktop_snapshot(&file, &mut None, true).is_err());
        let directory = home.path().join("Desktop");
        fs::create_dir(&directory).unwrap();
        std::os::unix::fs::symlink("loop", directory.join("loop")).unwrap();
        assert!(
            read_desktop_snapshot(&directory, &mut None, true).is_err(),
            "an unavailable target is not a complete listing"
        );
        fs::remove_file(directory.join("loop")).unwrap();
        assert_eq!(
            read_desktop_snapshot(&directory, &mut None, true).unwrap(),
            Some(vec![])
        );
    }
}
