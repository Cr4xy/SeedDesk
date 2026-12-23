//! Bounded remote file work; replies are reconciled with a tab and revision.
use crate::store::DiskSignature;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::mpsc,
};

pub fn is_remote(path: &Path) -> bool {
    seeddesk_app_services::network_locations_protocol::path_needs_worker(path)
}

/// Lexical check for session mount namespace; unlike is_remote, does not follow symlinks or
/// classify local aliases as remote.
pub(crate) fn writes_in_place(path: &Path) -> bool {
    path.starts_with(
        seeddesk_app_services::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY,
    ) && !path
        .components()
        .any(|part| part == std::path::Component::ParentDir)
}

pub enum Read {
    Open,
    Poll {
        id: String,
    },
    Reload {
        id: String,
        revision: u64,
        request: u64,
        save_ticket: u64,
    },
}
pub enum Job {
    Read {
        path: PathBuf,
        intent: Read,
        /// What the window shows, which the read admits the document for.
        shown: crate::app::Shown,
        /// The free memory a test states for the reader.
        free: crate::app::Stated,
        /// What the file looked like when it was last seen. While it still does, it is not read.
        seen: Option<DiskSignature>,
        /// Rung once the answer is there.
        wake: crate::wake::Wake,
    },
}
pub enum Answer {
    Question {
        job: Box<crate::saves::Job>,
        problem: crate::saves::Problem,
    },
    /// The file still looks the way it was last seen.
    Unchanged { path: PathBuf, id: String },
    Read {
        path: PathBuf,
        intent: Read,
        result: Result<(crate::representation::FileText, DiskSignature), crate::messages::Notice>,
    },
    Write {
        path: PathBuf,
        id: String,
        revision: crate::document::Version,
        ticket: u64,
        closing: bool,
        result: Result<DiskSignature, crate::messages::Notice>,
    },
}
impl Job {
    fn key(&self) -> String {
        match self {
            Self::Read {
                path,
                intent: Read::Open,
                ..
            } => format!("open:{path:?}"),
            Self::Read {
                intent: Read::Poll { id } | Read::Reload { id, .. },
                ..
            } => id.clone(),
        }
    }
}
pub struct Worker {
    send: mpsc::SyncSender<(String, Job)>,
    receive: mpsc::Receiver<(String, Answer)>,
    pending: BTreeSet<String>,
    /// An answer a waiter waited for, kept for [`Worker::take`].
    arrived: Option<(String, Answer)>,
}
fn looks_as_seen(path: &Path, seen: Option<DiskSignature>) -> bool {
    seen.is_some_and(|seen| {
        std::fs::metadata(path).is_ok_and(|found| found.is_file() && seen.matches_file(&found))
    })
}

impl Worker {
    /// Whether a tab's file is being read, which takes as long as its server does.
    pub fn reading(&self, id: &str) -> bool {
        self.pending.contains(id)
    }

    pub fn new() -> Self {
        let (send, work) = mpsc::sync_channel::<(String, Job)>(8);
        let (reply, receive) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            while let Ok((key, job)) = work.recv() {
                let Job::Read {
                    path,
                    intent,
                    shown,
                    free,
                    seen,
                    wake,
                } = job;
                let answer = match intent {
                    Read::Poll { id } if looks_as_seen(&path, seen) => {
                        Answer::Unchanged { path, id }
                    }
                    intent => Answer::Read {
                        result: crate::app::stated(free, || {
                            crate::app::read_text_file(&path, shown)
                        }),
                        path,
                        intent,
                    },
                };
                if reply.send((key, answer)).is_err() {
                    break;
                }
                wake.ring();
            }
        });
        Self {
            send,
            receive,
            pending: BTreeSet::new(),
            arrived: None,
        }
    }
    pub fn submit(&mut self, job: Job) -> bool {
        let key = job.key();
        if self.pending.len() >= 8 || self.pending.contains(&key) {
            return false;
        }
        if self.send.try_send((key.clone(), job)).is_err() {
            return false;
        }
        self.pending.insert(key);
        true
    }
    #[cfg(test)]
    pub fn wait(&mut self, timeout: std::time::Duration) -> bool {
        if self.arrived.is_none() {
            self.arrived = self.receive.recv_timeout(timeout).ok();
        }
        self.arrived.is_some()
    }
    pub fn take(&mut self) -> Option<Answer> {
        let (key, answer) = self
            .arrived
            .take()
            .or_else(|| self.receive.try_recv().ok())?;
        self.pending.remove(&key);
        Some(answer)
    }
}
pub(crate) fn write(
    path: &Path,
    text: &[u8],
    expected: crate::saves::Expected,
    create_only: bool,
) -> Result<DiskSignature, crate::saves::Problem> {
    use std::io::{Seek, SeekFrom, Write};
    // A network share or phone confirms a save only through its owner. Its
    // file is checked as it is now, replaced whole so a refused save leaves
    // it as it was, and read back like any other save.
    if let Some(share) = seeddesk_app_services::share_write::ShareFile::of(path) {
        let failed = |error: String| {
            crate::saves::Problem::Failed(crate::messages::path_error(
                "Could not save {path}: {error} The file there was not changed. Your draft is kept.",
                path,
                error,
                "Saving could not be finished. The file there was not changed. Your draft is kept.",
            ))
        };
        let current = match std::fs::File::open(path) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(failed(error.to_string())),
        };
        if !create_only {
            crate::saves::check_expected(current.as_ref(), expected)?;
        }
        share.save(text, !create_only).map_err(failed)?;
        let written = std::fs::File::open(path).map_err(|error| failed(error.to_string()))?;
        return crate::saves::verified_written(written, text);
    }
    let raw_failed =
        |error: std::io::Error| crate::saves::Problem::Failed(error.to_string().into());
    let (mut opened, created) = if create_only {
        (
            seeddesk_atomic_file::PinnedFile::create_new(path).map_err(raw_failed)?,
            true,
        )
    } else {
        match seeddesk_atomic_file::PinnedFile::open_exact(path) {
            Ok(file) => (file, false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                crate::saves::check_expected(None, expected)?;
                (
                    seeddesk_atomic_file::PinnedFile::create_new(path).map_err(raw_failed)?,
                    true,
                )
            }
            Err(error) => return Err(raw_failed(error)),
        }
    };
    // A new file was already checked against absence, before exclusive
    // creation; an existing one is checked before any truncation.
    if !created {
        crate::saves::check_expected(Some(opened.file()), expected)?;
    }
    let fail = |error: std::io::Error| {
        crate::saves::Problem::Failed(crate::messages::path_error(
            "Could not finish saving {path}: {error}. The file may be partial. Your draft is kept; check the remote file before retrying.",
            path,
            error,
            "Saving could not be finished. The file may be partial. Your draft is kept; check the remote file before retrying.",
        ))
    };
    opened.validate().map_err(fail)?;
    let file = opened.file_mut();
    file.set_len(0).map_err(fail)?;
    file.seek(SeekFrom::Start(0)).map_err(fail)?;
    file.write_all(text).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    let written = file.try_clone().map_err(fail)?;
    if created {
        opened.sync_directory().map_err(fail)?;
    }
    crate::saves::verified_written(written, text)
}
