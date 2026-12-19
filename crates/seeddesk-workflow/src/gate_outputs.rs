//! The files a gate writes below `.artifacts/` for a host to read, and the
//! one way a host opens them.
//!
//! A gate's outputs are written by the code under test, which can put
//! anything at these names: a named pipe, a device, a folder, or a link to
//! somewhere else. A host process (the Merge Manager, a chat's build broker,
//! a chat host) must never wait on such a file or follow a link in its path.
//! Every host read of a file a gate writes therefore goes through [`open`]
//! or [`read`], which resolve the name below the checkout's root with no
//! link anywhere in it and open it without waiting, refusing anything but a
//! regular file.
//!
//! A [`Name`] gives no path to open by hand: it implements no `AsRef<Path>`,
//! `Deref` or `Display`. Only [`fixture_path`] turns one into a path, for a
//! test that writes a gate's output; product code never calls it, and the
//! root `clippy.toml` refuses it outside a marked test fixture.

use std::{
    fmt,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Checks,
    Events,
    AcceptedRepositories,
    FlakeState,
}

/// The name of one file a gate writes for a host to read, below the root of
/// the checkout the gate ran in.
#[derive(Clone, PartialEq, Eq)]
pub struct Name {
    kind: Kind,
    attempt: Option<String>,
}

impl fmt::Debug for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Name")
            .field("kind", &self.kind)
            .field("attempt", &self.attempt)
            .finish()
    }
}

fn attempt_name(kind: Kind, attempt: &str) -> Name {
    Name {
        kind,
        attempt: Some(attempt.to_owned()),
    }
}

/// `.artifacts/gate-progress/<attempt>/checks.json`: the gate's summary of
/// the checks it executed.
#[must_use]
pub fn checks(attempt: &str) -> Name {
    attempt_name(Kind::Checks, attempt)
}

/// `.artifacts/gate-progress/<attempt>/events.jsonl`: the gate's trace.
#[must_use]
pub fn events(attempt: &str) -> Name {
    attempt_name(Kind::Events, attempt)
}

/// `.artifacts/gate-progress/<attempt>/accepted-repositories.json`: the
/// co-developed repositories, at their commits, that a passing gate accepted.
#[must_use]
pub fn accepted_repositories(attempt: &str) -> Name {
    attempt_name(Kind::AcceptedRepositories, attempt)
}

/// `.artifacts/flake-gate/state.json`: the running Flake Gate's state.
#[must_use]
pub fn flake_state() -> Name {
    Name {
        kind: Kind::FlakeState,
        attempt: None,
    }
}

fn relative(name: &Name) -> Option<PathBuf> {
    let attempt = name.attempt.as_deref().unwrap_or_default();
    let single = !attempt.is_empty() && !attempt.contains('/') && attempt != "." && attempt != "..";
    let progress = || Path::new(".artifacts/gate-progress").join(attempt);
    Some(match name.kind {
        Kind::FlakeState => PathBuf::from(".artifacts/flake-gate/state.json"),
        _ if !single => return None,
        Kind::Checks => progress().join("checks.json"),
        Kind::Events => progress().join("events.jsonl"),
        Kind::AcceptedRepositories => progress().join("accepted-repositories.json"),
    })
}

fn unnamed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "a gate output's attempt must be a single file name",
    )
}

/// Opens `name` under `root` read-only, close-on-exec, without waiting, and with no symlinks in its
/// path, returning `(file, size)`. Refuses pipes, devices, and folders with `InvalidInput` and
/// missing files with `NotFound`.
pub fn open(root: &Path, name: &Name) -> io::Result<(File, u64)> {
    let relative = relative(name).ok_or_else(unnamed)?;
    seeddesk_core::beneath::open_regular_file(root, &relative)
}

/// [`open`] and read at most `limit + 1` bytes, so a caller sees a file
/// larger than `limit` as more than `limit` bytes.
pub fn read(root: &Path, name: &Name, limit: u64) -> io::Result<Vec<u8>> {
    let (file, _) = open(root, name)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Returns the path of `name` under `root` for tests; product code must never call this and must
/// use `open` or `read` instead. Panics if `name`'s attempt is not a single filename.
#[must_use]
pub fn fixture_path(root: &Path, name: &Name) -> PathBuf {
    root.join(relative(name).expect("a fixture's attempt is a single file name"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::disallowed_methods)] // gate-output: writes a test fixture
    fn each_name_lies_where_the_gate_writes_it_and_opens_only_there() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let attempt = "0123abcd-7";
        for (name, expected) in [
            (
                checks(attempt),
                ".artifacts/gate-progress/0123abcd-7/checks.json",
            ),
            (
                events(attempt),
                ".artifacts/gate-progress/0123abcd-7/events.jsonl",
            ),
            (
                accepted_repositories(attempt),
                ".artifacts/gate-progress/0123abcd-7/accepted-repositories.json",
            ),
            (flake_state(), ".artifacts/flake-gate/state.json"),
        ] {
            let path = fixture_path(root, &name);
            assert_eq!(path, root.join(expected), "{name:?}");
            assert_eq!(
                open(root, &name).unwrap_err().kind(),
                io::ErrorKind::NotFound,
                "{name:?}"
            );
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(&path, expected.as_bytes()).unwrap();
            let (_, size) = open(root, &name).unwrap();
            assert_eq!(size, expected.len() as u64, "{name:?}");
            assert_eq!(read(root, &name, 4096).unwrap(), expected.as_bytes());
            assert_eq!(read(root, &name, 3).unwrap(), expected.as_bytes()[..4]);
        }
        for refused in ["", ".", "..", "a/b"] {
            assert_eq!(
                open(root, &checks(refused)).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{refused:?}"
            );
        }
        let debug = format!("{:?}", checks(attempt));
        assert!(
            debug.contains("Checks") && debug.contains(attempt),
            "{debug}"
        );
        assert!(!debug.contains(".artifacts"), "{debug}");
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // gate-output: writes a test fixture
    fn a_pipe_or_link_at_a_name_is_refused_without_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let pipe = fixture_path(root, &checks("pipe"));
        std::fs::create_dir_all(pipe.parent().unwrap()).unwrap();
        let named =
            std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(pipe.as_os_str()))
                .unwrap();
        // SAFETY: `named` is a valid NUL-terminated path for this call.
        assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read(root, &checks("pipe"), 16).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        seeddesk_atomic_file::write(root.join("outside.json"), b"{}").unwrap();
        let link = fixture_path(root, &checks("link"));
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(root.join("outside.json"), link).unwrap();
        assert!(read(root, &checks("link"), 16).is_err());
    }
}
