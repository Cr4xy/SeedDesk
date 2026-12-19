//! Bounded failure evidence a failing test keeps below its job run.
//!
//! A gate's Rust test job names a directory of its run's own output in
//! [`DIRECTORY`] (`scripts/test_job_rust.py`):
//! `.artifacts/test-jobs/runs/<job>/<run>/failure-evidence/`. The runtime and
//! the seal keep it writable in the otherwise read-only checkout. A test that
//! passes writes nothing there, and the job runner removes the directory when
//! nothing was kept.
//!
//! A fixture holding harness-generated data that would explain its failure —
//! synthetic PCM, its own processes' logs, the stage it reached — hands
//! bounded copies to [`on_failure`] while its test unwinds, before its
//! temporary directories are removed. The first such call makes the test's
//! own directory, `<test>-<id>/`, and names it in the test's output, which
//! the job log keeps. Every copy is limited, and its truncation is recorded
//! in `manifest.json` beside it, as is anything the test's byte budget left
//! out. Outside a job nothing is kept and the output says so.

use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

pub const DIRECTORY: &str = "SEEDDESK_TEST_FAILURE_EVIDENCE";

/// Everything one failing test keeps, all its files together.
pub const TEST_BYTES: u64 = 48 * 1024 * 1024;

/// The most a manifest may hold; a larger one is refused, never cut.
const MANIFEST_BYTES: usize = 256 * 1024;

const MANIFEST: &str = "manifest.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum End {
    Head,
    Tail,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Kept {
    pub file: String,
    pub source_bytes: u64,
    pub kept_bytes: u64,
    /// The end kept of a source longer than its limit or the test's
    /// remaining budget; `None` for a whole copy.
    pub truncated: Option<End>,
}

pub struct Sink {
    test: String,
    directory: PathBuf,
    used: u64,
    names: BTreeSet<String>,
    kept: Vec<Kept>,
    omitted: Vec<String>,
}

enum State {
    Unopened,
    Open(Sink),
    Unavailable,
}

static STATE: Mutex<State> = Mutex::new(State::Unopened);

/// Runs `keep` with the failing test's sink (initialized and logged once per process, or `None`
/// with one reason line); call only on failure, typically from `Drop` while
/// [`std::thread::panicking`].
pub fn on_failure<T>(keep: impl FnOnce(&mut Sink) -> T) -> Option<T> {
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if matches!(*state, State::Unopened) {
        *state = match Sink::open(std::env::var_os(DIRECTORY).map(PathBuf::from), test_name()) {
            Ok(sink) => {
                eprintln!(
                    "failure evidence of {} is kept in {} (manifest {MANIFEST})",
                    sink.test,
                    sink.directory.display()
                );
                State::Open(sink)
            }
            Err(reason) => {
                eprintln!("no failure evidence is kept: {reason}");
                State::Unavailable
            }
        };
    }
    match &mut *state {
        State::Open(sink) => Some(keep(sink)),
        _ => None,
    }
}

/// The test this process runs: the one named after `--exact`, as a sealed
/// copy is started, or else its thread's name.
fn test_name() -> String {
    let mut arguments = std::env::args().skip_while(|argument| argument != "--exact");
    arguments
        .nth(1)
        .or_else(|| std::thread::current().name().map(str::to_owned))
        .unwrap_or_else(|| "test".to_owned())
}

fn component(name: &str) -> String {
    name.replace("::", ".")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect()
}

/// Whether `directory` is a job run's output below a checkout's
/// `.artifacts/`, named without `..`.
pub(crate) fn acceptable(directory: &Path) -> bool {
    directory.is_absolute()
        && directory
            .components()
            .all(|part| !matches!(part, std::path::Component::ParentDir))
        && directory
            .ancestors()
            .skip(1)
            .any(|ancestor| ancestor.file_name() == Some(std::ffi::OsStr::new(".artifacts")))
}

impl Sink {
    fn open(root: Option<PathBuf>, test: String) -> Result<Self, String> {
        let root = root.ok_or_else(|| {
            format!("no {DIRECTORY} names a directory for it; only a Test Job's run keeps evidence")
        })?;
        if !acceptable(&root) {
            return Err(format!(
                "{DIRECTORY} names {}, which is not below a checkout's .artifacts/",
                root.display()
            ));
        }
        let identity = uuid::Uuid::new_v4().simple().to_string();
        let directory = root.join(format!("{}-{}", component(&test), &identity[..12]));
        fs::create_dir(&directory)
            .map_err(|error| format!("{} cannot be made: {error}", directory.display()))?;
        Ok(Self {
            test,
            directory,
            used: 0,
            names: BTreeSet::new(),
            kept: Vec::new(),
            omitted: Vec::new(),
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn test(&self) -> &str {
        &self.test
    }

    pub fn remaining(&self) -> u64 {
        TEST_BYTES - self.used
    }

    fn admit(&mut self, file: &str) -> io::Result<()> {
        if file.is_empty() || file == MANIFEST || component(file) != file || file.starts_with('.') {
            return Err(io::Error::other(format!(
                "{file:?} is not a plain evidence file name"
            )));
        }
        if !self.names.insert(file.to_owned()) {
            return Err(io::Error::other(format!("{file} is already kept")));
        }
        Ok(())
    }

    fn record(&mut self, file: &str, source_bytes: u64, kept: &[u8], end: End) -> io::Result<Kept> {
        seeddesk_atomic_file::write(self.directory.join(file), kept)?;
        let kept_bytes = kept.len() as u64;
        self.used += kept_bytes;
        let entry = Kept {
            file: file.to_owned(),
            source_bytes,
            kept_bytes,
            truncated: (kept_bytes < source_bytes).then_some(end),
        };
        if kept_bytes < source_bytes && self.remaining() == 0 {
            self.omitted.push(format!(
                "{file}: {} bytes beyond the test's {TEST_BYTES}-byte budget",
                source_bytes - kept_bytes
            ));
        }
        self.kept.push(entry.clone());
        Ok(entry)
    }

    pub fn keep_bytes(
        &mut self,
        file: &str,
        bytes: &[u8],
        limit: u64,
        end: End,
    ) -> io::Result<Kept> {
        self.admit(file)?;
        let allowed = usize::try_from(limit.min(self.remaining())).unwrap_or(usize::MAX);
        let kept = match end {
            End::Head => &bytes[..bytes.len().min(allowed)],
            End::Tail => &bytes[bytes.len().saturating_sub(allowed)..],
        };
        self.record(file, bytes.len() as u64, kept, end)
    }

    /// Keeps at most `limit` bytes of the file `source`, from `end`, as
    /// `file`, reading no more of it than it keeps.
    pub fn keep_file(
        &mut self,
        file: &str,
        source: &Path,
        limit: u64,
        end: End,
    ) -> io::Result<Kept> {
        self.admit(file)?;
        let mut input = File::open(source)?;
        let length = input.metadata()?.len();
        let allowed = limit.min(self.remaining()).min(length);
        if end == End::Tail {
            input.seek(SeekFrom::Start(length - allowed))?;
        }
        let mut kept = Vec::with_capacity(usize::try_from(allowed).unwrap_or(0));
        input.take(allowed).read_to_end(&mut kept)?;
        self.record(file, length, &kept, end)
    }

    pub fn omit(&mut self, what: impl Into<String>) {
        self.omitted.push(what.into());
    }

    pub fn write_manifest(&mut self, facts: serde_json::Value) -> io::Result<()> {
        let manifest = serde_json::json!({
            "schema": 1,
            "test": self.test,
            "byte_limit": TEST_BYTES,
            "files": self.kept,
            "omitted": self.omitted,
            "facts": facts,
        });
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        if bytes.len() > MANIFEST_BYTES {
            return Err(io::Error::other(format!(
                "a {}-byte manifest exceeds its {MANIFEST_BYTES}-byte bound",
                bytes.len()
            )));
        }
        seeddesk_atomic_file::write(self.directory.join(MANIFEST), bytes)
    }
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod tests;
